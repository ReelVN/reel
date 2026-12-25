use super::*;

#[test]
fn component_parts_keep_types_members_and_original_definitions_across_modules() {
    let (_project, root) = project_sources();
    let factory = r#"pub class Label {fn text(self)->string{"Title"} static fn zero()->int{0}}
pub fn parts()->dict { {body:Label(), names:["one","two"]} }
pub fn inferred(flag:bool){if flag{return 7;}11}
pub fn labels(){["one","two"]}
pub fn heading(){"Ready"}
"#;
    std::fs::write(root.join("ui.aside"), factory).unwrap();
    let source = r#"use game::ui::{parts,inferred,labels,heading,Label};
fn main(){let panel=parts();let title=panel.body.text();let name=panel.names[0];let count=inferred(true);let names=labels();names.len();let caption=heading();caption.byte_len();Label.zero();title;name;count;panel.body. }
"#;
    let main = file_uri(&root.join("main.aside")).unwrap();
    let mut workspace = Workspace::new(project_options());
    workspace.open(main.clone(), 1, source.into()).unwrap();
    for (needle, expected) in [
        ("title;", "title: string"),
        ("name;", "name: string"),
        ("count;", "count: int"),
        ("inferred(true)", "-> int"),
    ] {
        let hover = hover_at(&mut workspace, &main, position(source, needle, false));
        assert!(hover.contains(expected), "{needle}: {hover}");
    }
    let items = complete_at(&mut workspace, &main, position(source, "panel.body.", true));
    assert!(
        items
            .iter()
            .any(|item| item.label == "text" && item.kind == Some(CompletionItemKind::METHOD)),
        "{items:?}"
    );
    assert!(!items.iter().any(|item| item.label == "zero"));
    let items = complete_at(&mut workspace, &main, position(source, "Label.", true));
    assert!(items.iter().any(|item| item.label == "zero"));
    assert!(!items.iter().any(|item| item.label == "text"));
    let items = complete_at(&mut workspace, &main, position(source, "panel.", true));
    for name in ["get", "len", "has_own"] {
        assert!(
            items
                .iter()
                .any(|item| item.label == name && item.kind == Some(CompletionItemKind::METHOD)),
            "{items:?}"
        );
    }
    assert!(
        items
            .iter()
            .any(|item| item.label == "body" && item.kind == Some(CompletionItemKind::FIELD))
    );
    for (base, method) in [("names.", "append"), ("caption.", "byte_len")] {
        let items = complete_at(&mut workspace, &main, position(source, base, true));
        assert!(
            items
                .iter()
                .any(|item| item.label == method && item.kind == Some(CompletionItemKind::METHOD)),
            "{items:?}"
        );
    }
    let body = workspace
        .definition(&main, position(source, "body.text", false), Encoding::Utf16)
        .unwrap()
        .unwrap();
    assert_eq!(body.uri, file_uri(&root.join("ui.aside")).unwrap());
    assert_eq!(body.range.start, position(factory, "body:Label", false));
    let method = workspace
        .definition(&main, position(source, "text();", false), Encoding::Utf16)
        .unwrap()
        .unwrap();
    assert_eq!(method.uri, body.uri);
    assert_eq!(method.range.start, position(factory, "text(self)", false));
}
