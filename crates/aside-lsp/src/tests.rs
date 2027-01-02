use super::*;
use crate::{
    position::{Encoding, LineIndex},
    workspace::{Workspace, file_uri},
};
use aside_compiler::semantic::*;
use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::*;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use std::{str::FromStr, time::Duration};

mod builtin_methods;
mod dx_upgrades;
mod editor_feedback;
mod enum_and_navigation;
mod module_navigation;
mod source_inference;

#[test]
fn enum_declarations_complete_cases_and_preserve_payload_binding_types() {
    let source = r#"enum Menu { Back, Load(slot: int, note: string) }
fn main(selection: Menu) {
    let next = Menu.Load(slot: 3, note: "preview");
    let loaded = if let Menu.Load { slot, .. } = selection { slot + 2 } else { 0 };
    match selection { Menu.Back => 0, Menu.Load { slot, note: _ } => slot + 1 }
}"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    for access in ["next = Menu.", "selection { Menu."] {
        let cases = complete_at(&mut workspace, &uri(), position(source, access, true));
        assert!(
            ["Back", "Load"].into_iter().all(|case| cases.iter().any(
                |item| item.label == case && item.kind == Some(CompletionItemKind::ENUM_MEMBER)
            )),
            "{cases:?}"
        );
    }
    let declaration = workspace
        .definition(
            &uri(),
            position(source, "Load(slot: 3,", false),
            Encoding::Utf16,
        )
        .unwrap();
    assert!(declaration.is_some());
    let help = signature_at(
        &mut workspace,
        &uri(),
        position(source, "Menu.Load(", true),
        MarkupKind::PlainText,
    );
    assert!(
        help.signatures
            .iter()
            .any(|signature| signature.label.contains("slot: int")),
        "{help:?}"
    );
    for use_site in ["slot + 1", "slot + 2"] {
        let binding = workspace
            .hover(&uri(), position(source, use_site, false), Encoding::Utf16)
            .unwrap()
            .unwrap();
        assert!(hover_text(binding).contains("slot: int"));
    }
    let definition = workspace
        .definition(&uri(), position(source, "slot + 2", false), Encoding::Utf16)
        .unwrap()
        .unwrap();
    assert_eq!(definition.range.start, position(source, "slot, ..", false));
    let outside = complete_at(&mut workspace, &uri(), position(source, "else { ", true));
    assert!(!outside.iter().any(|item| item.label == "slot"));
}

#[test]
fn value_contracts_complete_record_fields_and_finite_arguments() {
    let source = r#"fn view() -> {node:int, caption:string} {{node:1, caption:"Back"}}
fn close(result: "back" | "title", fade: bool = true) {}
fn main() { let v = view(); v.node; close(fade:false, result: "back"); }"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let fields = complete_at(&mut workspace, &uri(), position(source, "v.node", true));
    assert!(
        fields
            .iter()
            .any(|item| item.label == "caption" && item.detail.as_deref() == Some("string")),
        "{fields:?}"
    );
    let options = complete_at(
        &mut workspace,
        &uri(),
        position(source, "close(fade:false, result:", true),
    );
    for label in ["\"back\"", "\"title\""] {
        assert!(
            options.iter().any(|item| item.label == label),
            "{options:?}"
        );
    }
}

#[test]
fn missing_members_report_utf16_ranges_and_clear_after_editing() {
    let source = "fn main(items:array){let title=\"中文🎮\";items.apend(1);}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let params = workspace.diagnostics(&uri(), Encoding::Utf16).unwrap();
    let diagnostics: Vec<_> = params.iter().flat_map(|p| &p.diagnostics).collect();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let diagnostic = diagnostics[0];
    assert_eq!(
        diagnostic.code,
        Some(NumberOrString::String("ASS017".into()))
    );
    let start = source.find("apend").unwrap();
    let lines = LineIndex::new(source);
    assert_eq!(
        diagnostic.range.start,
        lines.position(source, start, Encoding::Utf16).unwrap()
    );
    assert_eq!(
        diagnostic.range.end,
        lines.position(source, start + 5, Encoding::Utf16).unwrap()
    );
    workspace
        .open(uri(), 2, source.replace("apend", "append"))
        .unwrap();
    assert!(
        workspace
            .diagnostics(&uri(), Encoding::Utf16)
            .unwrap()
            .iter()
            .all(|p| p.diagnostics.is_empty())
    );
}

#[test]
fn is_guard_updates_hover_members_and_definition_in_captured_branch() {
    let source = "class Base{} class Child:Base{fn answer(self)->int{42}} fn inspect(value:Base){if value is Child{let callback=||value.answer();} let outside=value;}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let hover = hover_at(
        &mut workspace,
        &uri(),
        position(source, "value.answer", false),
    );
    assert!(hover.contains("value: Child"), "{hover}");
    let items = complete_at(
        &mut workspace,
        &uri(),
        position(source, "value.answer", true),
    );
    assert!(
        items
            .iter()
            .any(|item| item.label == "answer" && item.kind == Some(CompletionItemKind::METHOD)),
        "{items:?}"
    );
    let definition = workspace
        .definition(
            &uri(),
            position(source, "answer();", false),
            Encoding::Utf16,
        )
        .unwrap();
    assert!(definition.is_some());
    let outside = source.rfind("value;").unwrap();
    let at = LineIndex::new(source)
        .position(source, outside, Encoding::Utf16)
        .unwrap();
    let hover = hover_at(&mut workspace, &uri(), at);
    assert!(hover.contains("value: Base"), "{hover}");
}

#[test]
fn callable_types_offer_real_signature_positions_without_inventing_parameter_names() {
    let source = "fn invoke(callback:fn(int,int)->string){callback(1,2);}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let help = signature_at(
        &mut workspace,
        &uri(),
        position(source, "callback(1,", true),
        MarkupKind::PlainText,
    );
    assert_eq!(help.signatures[0].label, "fn callback(int, int) -> string");
    assert_eq!(help.active_parameter, Some(1));
    let parameters = help.signatures[0].parameters.as_ref().unwrap();
    assert_eq!(parameters[0].label, ParameterLabel::LabelOffsets([12, 15]));
    assert_eq!(parameters[1].label, ParameterLabel::LabelOffsets([17, 20]));
    let hover = hover_at(
        &mut workspace,
        &uri(),
        position(source, "callback(1", false),
    );
    assert!(hover.contains("fn callback(int, int) -> string"), "{hover}");
    let items = complete_at(&mut workspace, &uri(), position(source, "callback(", true));
    assert!(items.iter().all(|item| item.label != ":"));
    assert!(items.iter().any(|item| item.label == "callback" && item.kind == Some(CompletionItemKind::FUNCTION)));
    assert!(
        workspace
            .definition(
                &uri(),
                position(source, "callback(1", false),
                Encoding::Utf16
            )
            .unwrap()
            .is_some()
    );

    let literal = "\"😀 very long parameter value\"";
    let types = std::iter::repeat_n(literal, 5)
        .collect::<Vec<_>>()
        .join(",");
    let wrapped =
        format!("fn invoke(callback:fn({types})->string){{callback({literal},{literal});}}");
    workspace.open(uri(), 2, wrapped.clone()).unwrap();
    let help = signature_at(
        &mut workspace,
        &uri(),
        position(&wrapped, &format!("callback({literal},"), true),
        MarkupKind::PlainText,
    );
    let signature = &help.signatures[0];
    assert!(signature.label.starts_with("fn callback(\n"));
    assert_eq!(help.active_parameter, Some(1));
    let label: Vec<_> = signature.label.encode_utf16().collect();
    for parameter in signature.parameters.as_ref().unwrap() {
        let ParameterLabel::LabelOffsets([start, end]) = parameter.label else {
            panic!("unnamed callable parameter lost its offsets")
        };
        assert_eq!(
            String::from_utf16(&label[start as usize..end as usize]).unwrap(),
            literal
        );
    }
}

pub(crate) fn project_options() -> ServerOptions {
    ServerOptions {
        source_root: Some(|directory, exists| {
            directory
                .ancestors()
                .find(|root| exists(&root.join("src/main.aside")))
                .map(|root| root.join("src"))
        }),
        project_prefix: Some("game".into()),
        ..Default::default()
    }
}
fn project_sources() -> (tempfile::TempDir, std::path::PathBuf) {
    let project = tempfile::tempdir().unwrap();
    let source = project.path().join("src");
    std::fs::create_dir(&source).unwrap();
    (project, source)
}

fn position(source: &str, needle: &str, end: bool) -> Position {
    let offset = source.rfind(needle).unwrap() + if end { needle.len() } else { 0 };
    LineIndex::new(source)
        .position(source, offset, Encoding::Utf16)
        .unwrap()
}
fn uri() -> Uri {
    Uri::from_str("untitled:small.aside").unwrap()
}
fn hover_at(workspace: &mut Workspace, uri: &Uri, at: Position) -> String {
    hover_text(workspace.hover(uri, at, Encoding::Utf16).unwrap().unwrap())
}

fn complete_at(workspace: &mut Workspace, uri: &Uri, at: Position) -> Vec<CompletionItem> {
    workspace.complete(uri, at, Encoding::Utf16).unwrap()
}

fn signature_at(
    workspace: &mut Workspace,
    uri: &Uri,
    at: Position,
    markup: MarkupKind,
) -> SignatureHelp {
    workspace
        .signature(uri, at, Encoding::Utf16, &markup)
        .unwrap()
        .unwrap()
}

fn hover_text(value: Hover) -> String {
    match value.contents {
        HoverContents::Markup(markup) => markup.value,
        _ => panic!("expected Markdown hover"),
    }
}

#[test]
fn local_shadowing_docs_signature_and_recovery_use_original_scope() {
    let source = "/// Adds a value.\nfn add(value:int, step:int=2)->int {value+step}\nfn main(){let value=1; {let value=\"inner\"; value;} add(value, step:3);}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let local = complete_at(&mut workspace, &uri(), position(source, "value;}", false));
    let matches: Vec<_> = local.iter().filter(|item| item.label == "value").collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].detail.as_deref(), Some("string"));
    let hover = hover_at(&mut workspace, &uri(), position(source, "add(value", false));
    assert!(hover.contains("Adds a value."));
    assert!(hover.contains("step: int = 2"));
    let signature = signature_at(
        &mut workspace,
        &uri(),
        position(source, "step:3", true),
        MarkupKind::PlainText,
    );
    assert_eq!(signature.active_parameter, Some(1));
    assert!(signature.signatures[0].label.contains("value: int"));
    let definition = workspace
        .definition(
            &uri(),
            position(source, "add(value", false),
            Encoding::Utf16,
        )
        .unwrap()
        .unwrap();
    assert_eq!(definition.range.start, Position::new(1, 3));
    workspace
        .change(
            &uri(),
            2,
            vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "fn main(){let retained=1; retained. }".into(),
            }],
            Encoding::Utf16,
        )
        .unwrap();
    assert!(
        workspace
            .diagnostics(&uri(), Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
    assert!(
        workspace
            .complete(&uri(), Position::new(0, 33), Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|item| item.label == "retained")
    );
}

#[test]
fn unsaved_imports_missing_modules_and_close_invalidate_dependencies() {
    let (_project, root) = project_sources();
    let main = root.join("main.aside");
    let helper = root.join("helpers.aside");
    let source = "use game::helpers::add; fn main(){add(step:3);}";
    std::fs::write(&main, source).unwrap();
    let main_uri = file_uri(&main).unwrap();
    let helper_uri = file_uri(&helper).unwrap();
    let mut workspace = Workspace::new(project_options());
    workspace.open(main_uri.clone(), 1, source.into()).unwrap();
    assert!(
        workspace
            .diagnostics(&main_uri, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
    let helper_source = "/// Actual unsaved helper.\npub fn add(step:int=7)->int {step}";
    workspace
        .open(helper_uri.clone(), 1, helper_source.into())
        .unwrap();
    assert!(
        workspace
            .diagnostics(&main_uri, Encoding::Utf16)
            .unwrap()
            .iter()
            .all(|params| params.diagnostics.is_empty())
    );
    let definition = workspace
        .definition(
            &main_uri,
            position(source, "add(step", false),
            Encoding::Utf16,
        )
        .unwrap()
        .unwrap();
    assert_eq!(definition.uri, helper_uri);
    let hover = hover_at(
        &mut workspace,
        &main_uri,
        position(source, "add(step", false),
    );
    assert!(hover.contains("Actual unsaved helper."));
    assert!(hover.contains("step: int = 7"));
    workspace
        .change(
            &helper_uri,
            2,
            vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "pub fn add(step:string)->string {step}".into(),
            }],
            Encoding::Utf16,
        )
        .unwrap();
    assert!(
        workspace
            .diagnostics(&main_uri, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
    workspace.close(&helper_uri);
    assert!(
        workspace
            .diagnostics(&main_uri, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| {
                params.diagnostics.iter().any(|diagnostic| {
                    diagnostic.code == Some(NumberOrString::String("ASS013".into()))
                })
            })
    );
}

#[test]
fn multiple_nearest_projects_and_public_reexports_keep_real_definition() {
    let root = tempfile::tempdir().unwrap();
    let mut workspace = Workspace::new(project_options());
    let mut documents = Vec::new();
    for (name, ty, value) in [("first", "int", "1"), ("second", "string", "\"two\"")] {
        let project = root.path().join(name).join("src");
        std::fs::create_dir_all(project.join("ui")).unwrap();
        std::fs::write(project.join("main.aside"), "fn main(){}").unwrap();
        std::fs::write(
            project.join("helpers.aside"),
            format!("pub fn get()->{ty} {{{value}}}"),
        )
        .unwrap();
        std::fs::write(project.join("api.aside"), "pub use game::helpers::get;").unwrap();
        let uri = file_uri(&project.join("ui/scene.aside")).unwrap();
        let source = "use game::api::get; fn scene(){let value=get(); value;}";
        workspace.open(uri.clone(), 1, source.into()).unwrap();
        let hover = hover_at(&mut workspace, &uri, position(source, "value;", false));
        assert!(hover.contains(ty), "{hover}");
        assert_eq!(
            workspace
                .definition(&uri, position(source, "get();", false), Encoding::Utf16)
                .unwrap()
                .unwrap()
                .uri,
            file_uri(&project.join("helpers.aside")).unwrap()
        );
        documents.push((uri.clone(), workspace.snapshot(&uri).unwrap()));
    }
    let unrelated = file_uri(&root.path().join("main.aside")).unwrap();
    workspace
        .open(unrelated.clone(), 1, "fn main(){}".into())
        .unwrap();
    for (uri, before) in &documents {
        assert!(Arc::ptr_eq(
            &before.project,
            &workspace.snapshot(uri).unwrap().project
        ));
    }
    workspace.close(&unrelated);
}

#[test]
fn cross_module_inheritance_reuses_constructor_and_completion_declarations() {
    let (_project, root) = project_sources();
    let base = "pub class Base {let base_field:int=3; /// Creates the base scene.\nfn init(self,label:string=\"Default\",count:int=2){} /// Inherited action.\nfn inherited(self,step:int=7)->int {step} fn named(self,value:int=1)->int {value} /// Static base action.\nstatic fn static_base(value:int=11)->int {value}}";
    std::fs::write(root.join("base.aside"), base).unwrap();
    std::fs::write(root.join("middle.aside"),"use game::base::Base as Root; pub class Middle:Root {/// Replaces the base action.\nfn named(self,value:string=\"middle\")->string {value}}").unwrap();
    std::fs::write(
        root.join("child.aside"),
        "use game::middle::Middle as Parent; /// A derived scene.\npub class Child:Parent {}",
    )
    .unwrap();
    std::fs::write(
        root.join("api.aside"),
        "pub use game::child::Child as PublicChild;",
    )
    .unwrap();
    let source = "use game::api::PublicChild as Renamed; fn main(){let child=Renamed(label:\"x\",count:3); child.inherited(step:4); child.named(value:\"x\"); Renamed.static_base(value:12); child.base_field;}";
    let main = file_uri(&root.join("main.aside")).unwrap();
    let mut workspace = Workspace::new(project_options());
    workspace.open(main.clone(), 1, source.into()).unwrap();
    let diagnostics = workspace.diagnostics(&main, Encoding::Utf16).unwrap();
    assert!(
        diagnostics
            .iter()
            .all(|params| params.diagnostics.is_empty()),
        "{diagnostics:?}"
    );
    let signature = signature_at(
        &mut workspace,
        &main,
        position(source, "count:3", true),
        MarkupKind::PlainText,
    );
    assert!(
        signature.signatures[0]
            .label
            .contains("label: string = \"Default\", count: int = 2"),
        "{:?}",
        signature.signatures[0]
    );
    assert_eq!(signature.active_parameter, Some(1));
    assert!(!signature.signatures[0].label.contains("self"));
    let docs = signature.signatures[0].documentation.as_ref().unwrap();
    assert!(
        matches!(docs,Documentation::String(text) if text.contains("Creates the base scene.")&&text.contains("A derived scene.")),
        "{docs:?}"
    );
    let items = complete_at(
        &mut workspace,
        &main,
        position(source, "child.base_field", true),
    );
    assert!(
        items
            .iter()
            .any(|item| item.label == "base_field" && item.detail.as_deref() == Some("int"))
    );
    let inherited = items.iter().find(|item| item.label == "inherited").unwrap();
    assert!(inherited.detail.as_ref().unwrap().contains("step: int = 7"));
    assert!(
        matches!(&inherited.documentation,Some(Documentation::String(docs)) if docs.contains("Inherited action."))
    );
    let overrides: Vec<_> = items.iter().filter(|item| item.label == "named").collect();
    assert_eq!(overrides.len(), 1);
    assert!(
        overrides[0]
            .detail
            .as_ref()
            .unwrap()
            .contains("value: string = \"middle\"")
    );
    assert!(!items.iter().any(|item| item.label == "static_base"));
    let statics = complete_at(
        &mut workspace,
        &main,
        position(source, "Renamed.static_base", true),
    );
    let inherited = statics
        .iter()
        .find(|item| item.label == "static_base")
        .unwrap();
    assert!(
        inherited
            .detail
            .as_ref()
            .unwrap()
            .contains("value: int = 11")
    );
    assert!(
        !statics
            .iter()
            .any(|item| item.label == "base_field" || item.label == "inherited")
    );
    let definition = workspace
        .definition(
            &main,
            position(source, "child.inherited", true),
            Encoding::Utf16,
        )
        .unwrap()
        .unwrap();
    assert_eq!(definition.uri, file_uri(&root.join("base.aside")).unwrap());
    assert_eq!(
        definition.range.start,
        position(base, "inherited(self", false)
    );
    let base_uri = file_uri(&root.join("base.aside")).unwrap();
    workspace
        .open(
            base_uri.clone(),
            1,
            base.replace("Default", "Edited")
                .replace("Creates the base scene.", "Updated parent constructor."),
        )
        .unwrap();
    let edited = signature_at(
        &mut workspace,
        &main,
        position(source, "count:3", true),
        MarkupKind::PlainText,
    );
    assert!(
        edited.signatures[0]
            .label
            .contains("label: string = \"Edited\"")
    );
    assert!(
        matches!(&edited.signatures[0].documentation,Some(Documentation::String(docs)) if docs.contains("Updated parent constructor."))
    );
    workspace.close(&base_uri);
    let restored = signature_at(
        &mut workspace,
        &main,
        position(source, "count:3", true),
        MarkupKind::PlainText,
    );
    assert!(
        restored.signatures[0]
            .label
            .contains("label: string = \"Default\"")
    );
}

fn signature(parameters: Vec<ExternalParameter>, result: TypeHint) -> ExternalSignature {
    ExternalSignature {
        result_parameter: None,
        parameters,
        result,
        result_cases: Vec::new(),
        effect: CallEffect::NoWait,
        init_safe: Some(true),
        derived_safe: Some(true),
    }
}
fn parameter(name: &str, ty: TypeHint, default: bool) -> ExternalParameter {
    ExternalParameter {
        name: name.into(),
        ty,
        mutable: false,
        default,
        rest: false,
    }
}

#[test]
fn native_types_keep_nominal_members_readonly_defaults_and_definition_documents() {
    let node = "native::types::Node";
    let text = "native::types::Text";
    let reference = SymbolReference {
        module: "native::properties".into(),
        version: "1".into(),
        export: Some("width".into()),
    };
    let width = ExternalMember {
        symbol: ExternalSymbol::value("width", TypeHint::Int).with_reference(reference.clone()),
        write_type: None,
    };
    let writable = ExternalMember {
        symbol: ExternalSymbol::value("value", TypeHint::Int).with_reference(SymbolReference {
            module: "native::properties".into(),
            version: "1".into(),
            export: Some("value".into()),
        }),
        write_type: Some(TypeHint::Union(vec![
            TypeHint::Int,
            TypeHint::Named("binding".into()),
        ])),
    };
    let mut node_symbol = ExternalSymbol::value("Node", TypeHint::Named(node.into()));
    node_symbol.type_only = true;
    let doc_uri = Uri::from_str("aside-native:/types").unwrap();
    let document = "/// Node width.\nlet width: int = 12;\n";
    let start = document.find("width").unwrap() as u32;
    let context = HostContext {
        environment: HostEnvironment::new(
            [ExternalSymbol::function(
                "make",
                signature(Vec::new(), TypeHint::Named(text.into())),
            )]
            .into(),
            [ModuleInterface {
                canonical_path: "native::types".into(),
                version: "1".into(),
                exports: vec![
                    node_symbol,
                    ExternalSymbol::value("Text", TypeHint::Named(text.into())),
                ],
            }],
            vec![
                ExternalType {
                    name: node.into(),
                    bases: Vec::new(),
                    call: None,
                    await_result: None,
                    members: vec![width.clone(), writable.clone()],
                },
                ExternalType {
                    name: text.into(),
                    bases: vec![node.into()],
                    call: None,
                    await_result: None,
                    members: vec![width, writable],
                },
            ],
        ),
        declarations: vec![HostDeclaration {
            reference,
            signature: None,
            markdown: "Node width.".into(),
            definition: Some(HostLocation {
                uri: doc_uri.clone(),
                range: aside_compiler::TextRange::new(start.into(), (start + 5).into()),
            }),
            parameter_defaults: BTreeMap::new(),
            argument_choices: BTreeMap::new(),
            property_parameters: Vec::new(),
            parameter_documentation: BTreeMap::new(),
            property_groups: Vec::new(),
            property_default: Some("12".into()),
        }],
        documents: vec![HostDocument {
            references: Vec::new(),
            uri: doc_uri.clone(),
            text: Arc::from(document),
        }],
    };
    let source = "use native::types::{Node as HostNode, Text}; class Node{let local:int=1;} fn main(){let native:HostNode=make(); native.width; native.value; let local=Node(); local.local;}";
    let mut workspace = Workspace::new(ServerOptions {
        host: context,
        ..Default::default()
    });
    workspace.open(uri(), 1, source.into()).unwrap();
    assert!(
        workspace
            .diagnostics(&uri(), Encoding::Utf16)
            .unwrap()
            .iter()
            .all(|params| params.diagnostics.is_empty())
    );
    let native_items = complete_at(
        &mut workspace,
        &uri(),
        position(source, "native.width", true),
    );
    assert!(native_items.iter().any(|item| item.label == "width"));
    assert!(!native_items.iter().any(|item| item.label == "local"));
    let local_items = complete_at(
        &mut workspace,
        &uri(),
        position(source, "local.local", true),
    );
    assert!(local_items.iter().any(|item| item.label == "local"));
    assert!(!local_items.iter().any(|item| item.label == "width"));
    let hover = hover_at(
        &mut workspace,
        &uri(),
        position(source, "native.width", true),
    );
    assert!(hover.contains("width: int = 12"));
    assert!(hover.contains("Node width."));
    let write_hover = hover_at(
        &mut workspace,
        &uri(),
        position(source, "native.value", true),
    );
    assert!(write_hover.contains("let mut value: int"));
    assert!(write_hover.contains("Write type: int | binding"));
    assert_eq!(
        workspace
            .definition(
                &uri(),
                position(source, "native.width", true),
                Encoding::Utf16
            )
            .unwrap()
            .unwrap()
            .uri,
        doc_uri
    );
}

#[test]
fn nested_arguments_and_named_completion_use_direct_binding_positions() {
    let source = "fn sum(a:int,b:int)->int{a+b} fn take(first:int,second:int=2,third:int=3){} fn main(){take(sum(1,2), third:4);}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let signature = signature_at(
        &mut workspace,
        &uri(),
        position(source, "third:4", true),
        MarkupKind::PlainText,
    );
    assert_eq!(signature.active_parameter, Some(2));
    let items = complete_at(&mut workspace, &uri(), position(source, "third:4", true));
    assert!(!items.iter().any(|item| item.label == "first:"));
    assert!(!items.iter().any(|item| item.label == "third:"));
    assert!(items.iter().any(|item| item.label == "second:"));
}

#[test]
fn named_callable_and_await_protocols_keep_real_result_types() {
    let mut call = signature(
        vec![
            parameter("text", TypeHint::String, false),
            parameter("wait", TypeHint::Bool, true),
        ],
        TypeHint::Union(vec![
            TypeHint::Named("native::Speech".into()),
            TypeHint::Null,
        ]),
    );
    call.result_cases = vec![ExternalResultCase {
        parameter: "wait".into(),
        equals: Const::Bool(false),
        result: TypeHint::Named("native::Speech".into()),
        when_omitted: false,
    }];
    let context = HostContext {
        environment: HostEnvironment::new(
            [
                ExternalSymbol::value("actor", TypeHint::Named("native::Actor".into())),
                ExternalSymbol::value("task", TypeHint::Named("native::Task".into())),
            ]
            .into(),
            [],
            vec![
                ExternalType {
                    name: "native::Actor".into(),
                    bases: Vec::new(),
                    call: Some(ExternalSymbol::function("speak", call)),
                    await_result: None,
                    members: Vec::new(),
                },
                ExternalType {
                    name: "native::Task".into(),
                    bases: Vec::new(),
                    call: None,
                    await_result: Some(TypeHint::Named("native::Completion".into())),
                    members: Vec::new(),
                },
            ],
        ),
        ..Default::default()
    };
    let source = "fn main(){let alias=actor; let spoken=alias(\"Hi\",wait:false); let completed=await task; spoken; completed;}";
    let mut workspace = Workspace::new(ServerOptions {
        host: context,
        ..Default::default()
    });
    workspace.open(uri(), 1, source.into()).unwrap();
    assert!(
        workspace
            .diagnostics(&uri(), Encoding::Utf16)
            .unwrap()
            .iter()
            .all(|params| params.diagnostics.is_empty())
    );
    for (name, expected) in [
        ("spoken;", "native::Speech"),
        ("completed;", "native::Completion"),
    ] {
        let hover = hover_at(&mut workspace, &uri(), position(source, name, false));
        assert!(hover.contains(expected), "{hover}");
    }
    assert!(
        signature_at(
            &mut workspace,
            &uri(),
            position(source, "wait:false", true),
            MarkupKind::PlainText
        )
        .signatures[0]
            .label
            .contains("wait?: bool")
    );
    assert_eq!(
        crate::queries::hint_label(&TypeHint::Tuple(vec![TypeHint::Int])),
        "(int,)"
    );
    assert_eq!(
        crate::queries::hint_label(&TypeHint::Callable(
            Vec::new(),
            Box::new(TypeHint::Union(vec![TypeHint::Int, TypeHint::Null]))
        )),
        "fn() -> (int | null)"
    );
}

#[test]
fn watched_changes_refresh_both_importers_and_project_creation_recomputes_roots() {
    let (_project, root) = project_sources();
    let helper = root.join("helper.aside");
    std::fs::write(&helper, "pub fn value()->int{1}").unwrap();
    let source = "use game::helper::value; fn main(){let result=value(); result;}";
    let mut workspace = Workspace::new(project_options());
    let a = file_uri(&root.join("ui/a.aside")).unwrap();
    let b = file_uri(&root.join("ui/b.aside")).unwrap();
    workspace.open(a.clone(), 1, source.into()).unwrap();
    assert!(
        workspace
            .diagnostics(&a, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
    let main = file_uri(&root.join("main.aside")).unwrap();
    workspace
        .open(main.clone(), 1, "fn main(){}".into())
        .unwrap();
    for uri in [&a, &b] {
        if uri == &b {
            workspace.open(b.clone(), 1, source.into()).unwrap();
        }
        assert!(
            workspace
                .diagnostics(uri, Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|params| params.diagnostics.is_empty())
        );
        assert!(
            hover_at(&mut workspace, uri, position(source, "result;", false))
                .contains("result: int")
        );
    }
    std::fs::write(&helper, "pub fn value()->string{\"changed\"}").unwrap();
    workspace.invalidate_files([&file_uri(&helper).unwrap()]);
    for uri in [&a, &b] {
        assert!(
            hover_at(&mut workspace, uri, position(source, "result;", false))
                .contains("result: string")
        );
    }
    workspace.close(&main);
    assert!(
        workspace
            .diagnostics(&a, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
    std::fs::write(root.join("main.aside"), "fn main(){}").unwrap();
    workspace.invalidate_files([&main]);
    assert!(
        workspace
            .diagnostics(&a, Encoding::Utf16)
            .unwrap()
            .iter()
            .all(|params| params.diagnostics.is_empty())
    );
    std::fs::remove_file(root.join("main.aside")).unwrap();
    workspace.invalidate_files([&main]);
    assert!(
        workspace
            .diagnostics(&a, Encoding::Utf16)
            .unwrap()
            .iter()
            .any(|params| !params.diagnostics.is_empty())
    );
}

#[test]
fn formatting_reuses_syntax_and_preserves_negotiated_unicode_edit_ranges() {
    let source = "fn main(){let 文=\"😀\";unknown(1,2);}\r\n// 尾😀";
    for encoding in [Encoding::Utf8, Encoding::Utf16] {
        let mut workspace = Workspace::new(ServerOptions::default());
        workspace.open(uri(), 1, source.into()).unwrap();
        let edits = workspace.format(&uri(), encoding).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range.start, Position::new(0, 0));
        let last_line = source.rsplit('\n').next().unwrap();
        let end = match encoding {
            Encoding::Utf8 => last_line.len(),
            Encoding::Utf16 => last_line.encode_utf16().count(),
        };
        assert_eq!(edits[0].range.end, Position::new(1, end as u32));
        assert!(edits[0].new_text.contains("\"😀\""));
        assert!(edits[0].new_text.contains("// 尾😀"));
        assert_eq!(
            workspace.format(&uri(), encoding).unwrap(),
            edits,
            "formatting mutated the open document"
        );
        workspace
            .change(
                &uri(),
                2,
                vec![TextDocumentContentChangeEvent {
                    range: Some(edits[0].range),
                    range_length: None,
                    text: edits[0].new_text.clone(),
                }],
                encoding,
            )
            .unwrap();
        assert!(workspace.format(&uri(), encoding).unwrap().is_empty());
        assert!(
            workspace
                .diagnostics(&uri(), encoding)
                .unwrap()
                .iter()
                .any(|params| {
                    params
                        .diagnostics
                        .iter()
                        .any(|diagnostic| diagnostic.message.contains("unknown"))
                }),
            "formatting must preserve unresolved-name diagnostics"
        );
        workspace
            .change(
                &uri(),
                3,
                vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "fn main(){let 文=\"😀\";".into(),
                }],
                encoding,
            )
            .unwrap();
        assert!(
            workspace.format(&uri(), encoding).unwrap().is_empty(),
            "incomplete syntax must remain untouched"
        );
    }
}

fn response(connection: &Connection, id: i32) -> Response {
    loop {
        match connection
            .receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
        {
            Message::Response(response) if response.id == id.into() => return response,
            _ => {}
        }
    }
}
fn diagnostics(connection: &Connection) -> PublishDiagnosticsParams {
    loop {
        match connection
            .receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
        {
            Message::Notification(notification)
                if notification.method == "textDocument/publishDiagnostics" =>
            {
                return serde_json::from_value(notification.params).unwrap();
            }
            _ => {}
        }
    }
}

#[test]
fn queued_requests_cancel_or_retire_before_latest_version_queries_and_diagnostics() {
    let (server, client) = Connection::memory();
    client
        .sender
        .send(Request::new(1.into(), "initialize".into(), json!({"capabilities":{}})).into())
        .unwrap();
    client
        .sender
        .send(Notification::new("initialized".into(), json!({})).into())
        .unwrap();
    client
        .sender
        .send(
            Notification::new(
                "textDocument/didOpen".into(),
                json!({"textDocument":{
        "uri":uri(),"languageId":"aside","version":1,"text":"fn main(){missing;}"}}),
            )
            .into(),
        )
        .unwrap();
    let at = json!({"textDocument":{"uri":uri()},"position":{"line":0,"character":24}});
    client
        .sender
        .send(Request::new(2.into(), "textDocument/hover".into(), at.clone()).into())
        .unwrap();
    client
        .sender
        .send(Notification::new("$/cancelRequest".into(), json!({"id":2})).into())
        .unwrap();
    client
        .sender
        .send(Request::new(3.into(), "textDocument/completion".into(), at.clone()).into())
        .unwrap();
    for version in 2..=4 {
        client
            .sender
            .send(
                Notification::new(
                    "textDocument/didChange".into(),
                    json!({
            "textDocument":{"uri":uri(),"version":version},
            "contentChanges":[{"text":format!("fn main(){{let value={version};value;}}")}] }),
                )
                .into(),
            )
            .unwrap();
    }
    client
        .sender
        .send(Request::new(4.into(), "textDocument/hover".into(), at).into())
        .unwrap();
    let thread = std::thread::spawn(|| run_connection(server, ServerOptions::default()).unwrap());
    response(&client, 1);
    assert_eq!(
        response(&client, 2).response_result.unwrap_err().code,
        lsp_server::ErrorCode::RequestCanceled as i32
    );
    assert_eq!(
        response(&client, 3).response_result.unwrap_err().code,
        lsp_server::ErrorCode::ContentModified as i32
    );
    assert!(
        response(&client, 4)
            .response_result
            .unwrap()
            .to_string()
            .contains("value: int")
    );
    let latest = diagnostics(&client);
    assert_eq!(latest.version, Some(4));
    assert!(latest.diagnostics.is_empty());
    client
        .sender
        .send(Request::new(5.into(), "shutdown".into(), Value::Null).into())
        .unwrap();
    response(&client, 5);
    client
        .sender
        .send(Notification::new("exit".into(), Value::Null).into())
        .unwrap();
    thread.join().unwrap();
}
