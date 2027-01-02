use super::*;

#[test]
fn enum_and_type_alias_hover_docs_and_semantic_tokens() {
    let source = r#"/// Menu selection options.
enum Menu {
    /// Return to previous screen.
    Back,
    Load(slot: int),
}
/// Alias for menu choice.
type Choice = Menu;
fn handle(c: Choice) {
    match c {
        Menu.Back => 0,
        Menu.Load { slot } => slot,
    }
}"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();

    // Hover on enum declaration includes doc comment.
    let enum_hover = workspace
        .hover(&uri(), position(source, "Menu {", false), Encoding::Utf16)
        .unwrap()
        .expect("hover on enum declaration");
    let enum_text = format!("{enum_hover:?}");
    assert!(
        enum_text.contains("Menu selection options"),
        "expected enum doc comment in hover, got: {enum_text}"
    );

    // Hover on enum variant declaration includes doc comment.
    let variant_hover = workspace
        .hover(&uri(), position(source, "Back,", false), Encoding::Utf16)
        .unwrap()
        .expect("hover on enum variant");
    let variant_text = format!("{variant_hover:?}");
    assert!(
        variant_text.contains("Return to previous screen"),
        "expected variant doc comment in hover, got: {variant_text}"
    );

    // Hover on type alias declaration includes doc comment.
    let alias_hover = workspace
        .hover(
            &uri(),
            position(source, "Choice = Menu", false),
            Encoding::Utf16,
        )
        .unwrap()
        .expect("hover on type alias");
    let alias_text = format!("{alias_hover:?}");
    assert!(
        alias_text.contains("Alias for menu choice"),
        "expected type alias doc comment in hover, got: {alias_text}"
    );

    // Semantic tokens include ENUM (8) and ENUM_MEMBER (9).
    let tokens = workspace.semantic_tokens(&uri(), Encoding::Utf16).unwrap();
    let types: Vec<u32> = tokens.data.iter().map(|t| t.token_type).collect();
    assert!(
        types.contains(&8),
        "expected ENUM semantic token (8), got {types:?}"
    );
    assert!(
        types.contains(&9),
        "expected ENUM_MEMBER semantic token (9), got {types:?}"
    );
}

#[test]
fn references_and_rename_cover_enum_variants_and_class_members() {
    let source = r#"enum State { Idle, Running(speed: int) }
class Counter {
    let mut value: int = 0;
    fn bump(self) {
        self.value = self.value + 1;
    }
}
fn run(s: State, c: Counter) {
    let next = State.Idle;
    c.bump();
    let v = c.value;
    match s {
        State.Idle => v,
        State.Running { speed } => speed,
    }
}"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();

    // References to enum variant `Idle`: declaration + expression + match arm = 3.
    let variant_refs = workspace
        .references(
            &uri(),
            position(source, "Idle, Running", false),
            Encoding::Utf16,
            true,
        )
        .unwrap();
    assert_eq!(
        variant_refs.len(),
        3,
        "expected 3 references to State.Idle: {variant_refs:?}"
    );

    // Rename enum variant `Idle` -> `Waiting`.
    let edit = workspace
        .rename(
            &uri(),
            position(source, "Idle, Running", false),
            "Waiting",
            Encoding::Utf16,
            false,
        )
        .unwrap()
        .expect("rename edit for enum variant");
    let edits: Vec<_> = edit
        .changes
        .unwrap()
        .into_iter()
        .find(|(doc_uri, _)| doc_uri == &uri())
        .map(|(_, edits)| edits)
        .unwrap_or_default();
    assert_eq!(
        edits.len(),
        3,
        "expected 3 rename edits for Idle: {edits:?}"
    );

    // References to class field `value`: declaration + self.value (x2) + c.value = 4.
    let field_refs = workspace
        .references(
            &uri(),
            position(source, "value: int", false),
            Encoding::Utf16,
            true,
        )
        .unwrap();
    assert_eq!(
        field_refs.len(),
        4,
        "expected 4 references to Counter.value: {field_refs:?}"
    );

    // References to class method `bump`: declaration + c.bump() = 2.
    let method_refs = workspace
        .references(
            &uri(),
            position(source, "bump()", false),
            Encoding::Utf16,
            true,
        )
        .unwrap();
    assert_eq!(
        method_refs.len(),
        2,
        "expected 2 references to Counter.bump: {method_refs:?}"
    );

    // Conflict check: renaming `Idle` to `Running` must fail.
    let conflict = workspace.rename(
        &uri(),
        position(source, "Idle, Running", false),
        "Running",
        Encoding::Utf16,
        false,
    );
    assert!(
        conflict.is_err(),
        "expected rename conflict when renaming Idle to Running"
    );
}

#[test]
fn utf8_multibyte_folding_does_not_panic() {
    let source = "fn greet() {\n    let msg = \"你好世界🎉\";\n    return msg;\n}";
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();
    let ranges = workspace.folding_ranges(&uri()).unwrap();
    assert!(!ranges.is_empty(), "expected folding range for greet()");
}

#[test]
fn document_links_resolve_into_resources_root() {
    let temp = tempfile::tempdir().unwrap();
    let resources_dir = temp.path().join("resources");
    std::fs::create_dir_all(resources_dir.join("bg")).unwrap();
    let asset = resources_dir.join("bg/room.png");
    std::fs::write(&asset, b"png").unwrap();

    let scripts_dir = temp.path().join("scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    let script_path = scripts_dir.join("main.as");
    let source = r#"fn scene() {
    let a = "bg/room.png";
    let b = "resources/bg/room.png";
}"#;
    std::fs::write(&script_path, source).unwrap();

    fn watch_root(path: &std::path::Path) -> Option<std::path::PathBuf> {
        path.parent()?.parent().map(|root| root.join("resources"))
    }
    let mut workspace = Workspace::new(ServerOptions {
        source_watch_root: Some(watch_root),
        ..ServerOptions::default()
    });
    let doc_uri = file_uri(&script_path).unwrap();
    workspace.open(doc_uri.clone(), 1, source.into()).unwrap();

    let links = workspace.document_links(&doc_uri, Encoding::Utf16).unwrap();
    assert_eq!(
        links.len(),
        2,
        "expected both resource paths to resolve as links: {links:?}"
    );
}
