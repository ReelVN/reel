use super::*;

fn apply_edits(source: &str, edits: &[TextEdit], encoding: Encoding) -> String {
    let lines = LineIndex::new(source);
    let mut byte_edits: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|edit| {
            let start = lines.offset(source, edit.range.start, encoding).unwrap();
            let end = lines.offset(source, edit.range.end, encoding).unwrap();
            (start, end, edit.new_text.as_str())
        })
        .collect();
    byte_edits.sort_by_key(|edit| std::cmp::Reverse((edit.0, edit.1)));
    let mut output = source.to_owned();
    for (start, end, replacement) in byte_edits {
        output.replace_range(start..end, replacement);
    }
    output
}

fn edits_for_uri(edit: &WorkspaceEdit, target: &Uri) -> Vec<TextEdit> {
    if let Some(DocumentChanges::Edits(doc_edits)) = &edit.document_changes {
        return doc_edits
            .iter()
            .filter(|doc| doc.text_document.uri == *target)
            .flat_map(|doc| {
                doc.edits.iter().map(|item| match item {
                    OneOf::Left(text_edit) => text_edit.clone(),
                    OneOf::Right(annotated) => annotated.text_edit.clone(),
                })
            })
            .collect();
    }
    edit.changes
        .as_ref()
        .and_then(|changes| changes.get(target))
        .cloned()
        .unwrap_or_default()
}

fn action_for_title<'a>(actions: &'a [CodeActionOrCommand], needle: &str) -> &'a CodeAction {
    actions
        .iter()
        .filter_map(|item| match item {
            CodeActionOrCommand::CodeAction(action) => Some(action),
            CodeActionOrCommand::Command(_) => None,
        })
        .find(|action| action.title.contains(needle))
        .unwrap_or_else(|| panic!("missing code action containing {needle:?}: {actions:?}"))
}

#[test]
fn rename_handles_shadowed_locals_functions_classes_and_unicode() {
    let source = r#"class Actor {}
fn greet(name: string) -> string {
    let label = name;
    {
        let label = "inner";
        label;
    }
    let 旁白 = label;
    旁白
}
fn main(a: Actor) {
    greet("world");
}"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();

    // Prepare rename on outer `label`
    let outer_pos = position(source, "let label = name", false);
    let outer_pos = Position::new(outer_pos.line, outer_pos.character + 4);
    let prepared = workspace
        .prepare_rename(&uri(), outer_pos, Encoding::Utf16)
        .unwrap()
        .unwrap();
    match prepared {
        PrepareRenameResponse::RangeWithPlaceholder { placeholder, .. } => {
            assert_eq!(placeholder, "label");
        }
        other => panic!("unexpected prepareRename response: {other:?}"),
    }

    // Rename outer `label` -> `greeting` (inner shadowed `label` must stay untouched)
    let edit = workspace
        .rename(&uri(), outer_pos, "greeting", Encoding::Utf16, false)
        .unwrap()
        .unwrap();
    let updated = apply_edits(source, &edits_for_uri(&edit, &uri()), Encoding::Utf16);
    assert!(updated.contains("let greeting = name;"), "{updated}");
    assert!(updated.contains("let 旁白 = greeting;"), "{updated}");
    assert!(updated.contains("let label = \"inner\";"), "{updated}");
    assert!(updated.contains("\n        label;"), "{updated}");

    // Rename function `greet` -> `welcome`
    let edit = workspace
        .rename(
            &uri(),
            position(source, "greet(\"world\")", false),
            "welcome",
            Encoding::Utf16,
            true,
        )
        .unwrap()
        .unwrap();
    let updated = apply_edits(source, &edits_for_uri(&edit, &uri()), Encoding::Utf16);
    assert!(updated.contains("fn welcome(name: string)"), "{updated}");
    assert!(updated.contains("welcome(\"world\");"), "{updated}");

    // Rename class `Actor` -> `Character`
    let edit = workspace
        .rename(
            &uri(),
            position(source, "Actor)", false),
            "Character",
            Encoding::Utf16,
            false,
        )
        .unwrap()
        .unwrap();
    let updated = apply_edits(source, &edits_for_uri(&edit, &uri()), Encoding::Utf16);
    assert!(updated.contains("class Character {}"), "{updated}");
    assert!(updated.contains("fn main(a: Character)"), "{updated}");

    // Rename Unicode identifier `旁白` -> `解说`
    let edit = workspace
        .rename(
            &uri(),
            position(source, "旁白 = label", false),
            "解说",
            Encoding::Utf16,
            false,
        )
        .unwrap()
        .unwrap();
    let updated = apply_edits(source, &edits_for_uri(&edit, &uri()), Encoding::Utf16);
    assert!(updated.contains("let 解说 = label;"), "{updated}");
    assert!(updated.contains("\n    解说\n}"), "{updated}");

    // Identifier validation rejects keywords, invalid tokens, `_`, and empty strings.
    for invalid in ["", "_", "fn", "let", "123", "a b", "foo-bar"] {
        assert!(
            workspace
                .rename(&uri(), outer_pos, invalid, Encoding::Utf16, false)
                .is_err(),
            "expected invalid identifier rejection for {invalid:?}"
        );
    }

    // Prepare rename on a keyword returns None.
    assert!(
        workspace
            .prepare_rename(&uri(), position(source, "fn greet", false), Encoding::Utf16)
            .unwrap()
            .is_none()
    );
}

#[test]
fn rename_does_not_cross_projects_with_identical_module_paths() {
    let (_first, first) = project_sources();
    let (_second, second) = project_sources();
    let mut workspace = Workspace::new(project_options());
    let helper = "pub fn greet() {}";
    let main = "use game::helper::greet; fn main() { greet(); }";
    for root in [&first, &second] {
        for (file, text) in [("main.aside", main), ("helper.aside", helper)] {
            let path = root.join(file);
            std::fs::write(&path, text).unwrap();
            workspace
                .open(file_uri(&path).unwrap(), 1, text.into())
                .unwrap();
        }
    }
    let source = file_uri(&first.join("helper.aside")).unwrap();
    let edit = workspace
        .rename(
            &source,
            position(helper, "greet", false),
            "welcome",
            Encoding::Utf16,
            true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(edits_for_uri(&edit, &source).len(), 1);
    assert_eq!(
        edits_for_uri(&edit, &file_uri(&first.join("main.aside")).unwrap()).len(),
        2
    );
    for file in ["main.aside", "helper.aside"] {
        assert!(edits_for_uri(&edit, &file_uri(&second.join(file)).unwrap()).is_empty());
    }
}

#[test]
fn rename_rejects_a_conflicting_declaration_in_the_same_scope() {
    let mut workspace = Workspace::new(ServerOptions::default());
    let source = "fn main() { let first = 1; let second = 2; first + second; }";
    workspace.open(uri(), 1, source.into()).unwrap();
    assert!(
        workspace
            .rename(
                &uri(),
                position(source, "first", false),
                "second",
                Encoding::Utf16,
                false
            )
            .is_err()
    );
}

#[test]
fn rename_across_modules_respects_exports_and_import_aliases() {
    let (_project, root) = project_sources();
    let helper_source = "pub fn greet() -> int { 1 }";
    let main_source = "use game::helper::greet;\nfn main() { greet(); }";
    let aliased_source = "use game::helper::greet as hello;\nfn run() { hello(); }";
    std::fs::write(root.join("helper.aside"), helper_source).unwrap();
    std::fs::write(root.join("main.aside"), main_source).unwrap();
    std::fs::write(root.join("aliased.aside"), aliased_source).unwrap();

    let helper_uri = file_uri(&root.join("helper.aside")).unwrap();
    let main_uri = file_uri(&root.join("main.aside")).unwrap();
    let aliased_uri = file_uri(&root.join("aliased.aside")).unwrap();

    let mut workspace = Workspace::new(project_options());
    workspace
        .open(helper_uri.clone(), 1, helper_source.into())
        .unwrap();
    workspace
        .open(aliased_uri.clone(), 1, aliased_source.into())
        .unwrap();

    // 1. Renaming the exported symbol `greet` updates helper.aside, closed main.aside,
    //    and the imported name in aliased.aside while preserving the local alias `hello`.
    let edit = workspace
        .rename(
            &helper_uri,
            position(helper_source, "greet()", false),
            "welcome",
            Encoding::Utf16,
            false,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        apply_edits(
            helper_source,
            &edits_for_uri(&edit, &helper_uri),
            Encoding::Utf16
        ),
        "pub fn welcome() -> int { 1 }"
    );
    assert_eq!(
        apply_edits(
            main_source,
            &edits_for_uri(&edit, &main_uri),
            Encoding::Utf16
        ),
        "use game::helper::welcome;\nfn main() { welcome(); }"
    );
    assert_eq!(
        apply_edits(
            aliased_source,
            &edits_for_uri(&edit, &aliased_uri),
            Encoding::Utf16
        ),
        "use game::helper::welcome as hello;\nfn run() { hello(); }"
    );

    // 2. Renaming the local alias `hello` updates ONLY aliased.aside and leaves helper.aside intact.
    let edit = workspace
        .rename(
            &aliased_uri,
            position(aliased_source, "hello();", false),
            "hi",
            Encoding::Utf16,
            false,
        )
        .unwrap()
        .unwrap();
    assert!(edits_for_uri(&edit, &helper_uri).is_empty());
    assert!(edits_for_uri(&edit, &main_uri).is_empty());
    assert_eq!(
        apply_edits(
            aliased_source,
            &edits_for_uri(&edit, &aliased_uri),
            Encoding::Utf16
        ),
        "use game::helper::greet as hi;\nfn run() { hi(); }"
    );
}

#[test]
fn rename_rejects_host_symbols_and_native_documents() {
    let mut options = ServerOptions::default();
    let host_fn = ExternalSymbol::function(
        "say",
        signature(
            vec![parameter("text", TypeHint::String, false)],
            TypeHint::Null,
        ),
    )
    .with_reference(SymbolReference {
        module: "native".into(),
        version: "1".into(),
        export: Some("say".into()),
    });
    options.host.environment = HostEnvironment::new(
        [host_fn.clone()].into(),
        [ModuleInterface {
            canonical_path: "native".into(),
            version: "1".into(),
            exports: vec![host_fn],
        }],
        Vec::new(),
    );
    let source = "fn main() { say(\"hi\"); }";
    let mut workspace = Workspace::new(options);
    workspace.open(uri(), 1, source.into()).unwrap();

    assert!(
        workspace
            .prepare_rename(&uri(), position(source, "say(", false), Encoding::Utf16)
            .unwrap()
            .is_none()
    );
    assert!(
        workspace
            .rename(
                &uri(),
                position(source, "say(", false),
                "speak",
                Encoding::Utf16,
                false
            )
            .is_err()
    );

    let native_uri = Uri::from_str("aside-native://builtins/v1.aside").unwrap();
    assert!(
        workspace
            .prepare_rename(&native_uri, Position::new(0, 0), Encoding::Utf16)
            .unwrap()
            .is_none()
    );
    assert!(
        workspace
            .rename(
                &native_uri,
                Position::new(0, 0),
                "foo",
                Encoding::Utf16,
                false
            )
            .is_err()
    );
}

#[test]
fn folding_ranges_cover_blocks_declarations_match_collections_imports_and_comments() {
    let source = r#"// Header line 1
// Header line 2
// Header line 3

use a::one;
use a::two;

/* Block comment
   spanning lines */
class Hero {
    let name: string = "Ada";
    fn speak(self) {
        let items = [
            1,
            2,
        ];
        let info = {
            a: 1,
            b: 2,
        };
        match items {
            1 =>
                info,
            _ => {
                info
            },
        }
    }
}
"#;
    let mut workspace = Workspace::new(ServerOptions::default());
    workspace.open(uri(), 1, source.into()).unwrap();

    let folds = workspace.folding_ranges(&uri()).unwrap();
    let has_fold = |start: u32, end: u32, kind: Option<FoldingRangeKind>| {
        folds
            .iter()
            .any(|fold| fold.start_line == start && fold.end_line == end && fold.kind == kind)
    };

    // Consecutive line comments (lines 0..=2)
    assert!(
        has_fold(0, 2, Some(FoldingRangeKind::Comment)),
        "missing line comment fold: {folds:?}"
    );
    // Consecutive use declarations (lines 4..=5)
    assert!(
        has_fold(4, 5, Some(FoldingRangeKind::Imports)),
        "missing imports fold: {folds:?}"
    );
    // Block comment (lines 7..=8)
    assert!(
        has_fold(7, 8, Some(FoldingRangeKind::Comment)),
        "missing block comment fold: {folds:?}"
    );
    // Class body (line 9 `{` to line 28 `}` -> folds 9..=27)
    assert!(has_fold(9, 27, None), "missing class fold: {folds:?}");
    // Function body (line 11 `{` to line 27 `}` -> folds 11..=26)
    assert!(has_fold(11, 26, None), "missing fn block fold: {folds:?}");
    // Multi-line array (line 12 `[` to line 15 `]` -> folds 12..=14)
    assert!(has_fold(12, 14, None), "missing array fold: {folds:?}");
    // Multi-line object (line 16 `{` to line 19 `}` -> folds 16..=18)
    assert!(has_fold(16, 18, None), "missing object fold: {folds:?}");
    // Match expression (line 20 `{` to line 26 `}` -> folds 20..=25)
    assert!(has_fold(20, 25, None), "missing match fold: {folds:?}");
    // Non-block multi-line match arm (lines 21..=22)
    assert!(has_fold(21, 22, None), "missing match arm fold: {folds:?}");
    // Block match arm (line 23 `{` to line 25 `}` -> folds 23..=24)
    assert!(
        has_fold(23, 24, None),
        "missing match arm block fold: {folds:?}"
    );
}

#[test]
fn workspace_symbols_index_open_and_closed_project_files_with_ranking() {
    let (_project, root) = project_sources();
    std::fs::write(
        root.join("main.aside"),
        "fn main() {}\nclass SceneController { fn start(self) {} }",
    )
    .unwrap();
    std::fs::write(
        root.join("dialogue.aside"),
        "pub enum DialogueMood { Happy, Sad }\npub type DialogueLine = { text: string };\npub fn play_dialogue() {}",
    )
    .unwrap();

    let main_uri = file_uri(&root.join("main.aside")).unwrap();
    let dialogue_uri = file_uri(&root.join("dialogue.aside")).unwrap();

    let mut workspace = Workspace::new(project_options());
    // Open only main.aside — dialogue.aside is closed on disk and should still be indexed.
    workspace
        .open(
            main_uri.clone(),
            1,
            "fn main() {}\nclass SceneController { fn start(self) {} }".into(),
        )
        .unwrap();

    let all = workspace.workspace_symbols("", Encoding::Utf16).unwrap();
    for expected in [
        "main",
        "SceneController",
        "start",
        "DialogueMood",
        "Happy",
        "DialogueLine",
        "play_dialogue",
    ] {
        assert!(
            all.iter().any(|symbol| symbol.name == expected),
            "missing workspace symbol {expected}: {all:?}"
        );
    }

    // Prefix match ranks before substring match.
    let dialogue_hits = workspace
        .workspace_symbols("dialogue", Encoding::Utf16)
        .unwrap();
    assert!(dialogue_hits.len() >= 3, "{dialogue_hits:?}");
    assert!(
        dialogue_hits[0].name.starts_with("Dialogue"),
        "prefix should rank first: {dialogue_hits:?}"
    );
    assert!(
        dialogue_hits
            .iter()
            .any(|symbol| symbol.name == "play_dialogue" && symbol.location.uri == dialogue_uri),
        "{dialogue_hits:?}"
    );

    // Fuzzy subsequence match (`sc` matches `SceneController`).
    let fuzzy = workspace.workspace_symbols("sc", Encoding::Utf16).unwrap();
    assert!(
        fuzzy.iter().any(|symbol| symbol.name == "SceneController"),
        "{fuzzy:?}"
    );

    // Open overlay takes precedence over disk content.
    workspace
        .open(
            dialogue_uri.clone(),
            2,
            "pub fn updated_overlay_symbol() {}".into(),
        )
        .unwrap();
    let overlay_hits = workspace
        .workspace_symbols("overlay", Encoding::Utf16)
        .unwrap();
    assert_eq!(overlay_hits.len(), 1);
    assert_eq!(overlay_hits[0].name, "updated_overlay_symbol");
    assert!(
        workspace
            .workspace_symbols("play_dialogue", Encoding::Utf16)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn document_links_resolve_module_imports_and_existing_asset_paths() {
    let (project, root) = project_sources();
    std::fs::write(root.join("helpers.aside"), "pub fn greet() {}").unwrap();
    let assets_dir = project.path().join("assets");
    std::fs::create_dir(&assets_dir).unwrap();
    let bg_file = assets_dir.join("bg.png");
    std::fs::write(&bg_file, b"png").unwrap();

    let source = r#"use game::helpers::greet;
fn main(name: string) {
    let ok = "assets/bg.png";
    let missing = "assets/does_not_exist.png";
    let dynamic = "assets/{name}.png";
    let escaped = "../secret.png";
}"#;
    let main_uri = file_uri(&root.join("main.aside")).unwrap();
    let helpers_uri = file_uri(&root.join("helpers.aside")).unwrap();
    let bg_uri = file_uri(&bg_file).unwrap();

    let mut workspace = Workspace::new(project_options());
    workspace.open(main_uri.clone(), 1, source.into()).unwrap();

    let links = workspace
        .document_links(&main_uri, Encoding::Utf16)
        .unwrap();
    assert_eq!(links.len(), 2, "{links:?}");

    let import_link = links
        .iter()
        .find(|link| link.target.as_ref() == Some(&helpers_uri))
        .expect("missing module import link");
    assert_eq!(
        import_link.range,
        Range::new(
            position(source, "game::helpers", false),
            position(source, "game::helpers", true)
        )
    );

    let asset_link = links
        .iter()
        .find(|link| link.target.as_ref() == Some(&bg_uri))
        .expect("missing asset link");
    assert_eq!(
        asset_link.range,
        Range::new(
            position(source, "assets/bg.png", false),
            position(source, "assets/bg.png", true)
        )
    );

    // Native documents return no links.
    let native_uri = Uri::from_str("aside-native://builtins/v1.aside").unwrap();
    assert!(
        workspace
            .document_links(&native_uri, Encoding::Utf16)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn quick_fixes_offer_safe_fixes_for_semantic_diagnostics() {
    // 1. ImmutableBinding -> `let mut`
    {
        let source = "fn main() { let count = 1; count = 2; }";
        let mut workspace = Workspace::new(ServerOptions::default());
        workspace.open(uri(), 1, source.into()).unwrap();
        let pos = position(source, "count = 2", false);
        let actions = workspace
            .quick_fixes(
                CodeActionParams {
                    text_document: TextDocumentIdentifier::new(uri()),
                    range: Range::new(pos, pos),
                    context: CodeActionContext::default(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                Encoding::Utf16,
            )
            .unwrap();
        let action = action_for_title(&actions, "Make `count` mutable");
        let fixed = apply_edits(
            source,
            &edits_for_uri(action.edit.as_ref().unwrap(), &uri()),
            Encoding::Utf16,
        );
        assert_eq!(fixed, "fn main() { let mut count = 1; count = 2; }");
        workspace.open(uri(), 2, fixed).unwrap();
        assert!(
            workspace
                .diagnostics(&uri(), Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|d| d.diagnostics.is_empty())
        );
    }

    // 2. UnusedResult -> `let _ = ...`
    {
        let mut options = ServerOptions::default();
        let mut must_use = ExternalSymbol::function("make_node", signature(vec![], TypeHint::Int));
        must_use.must_use_result = true;
        options.host.environment = HostEnvironment::new([must_use].into(), [], Vec::new());
        let source = "fn main() { make_node(); }";
        let mut workspace = Workspace::new(options);
        workspace.open(uri(), 1, source.into()).unwrap();
        let pos = position(source, "make_node()", false);
        let actions = workspace
            .quick_fixes(
                CodeActionParams {
                    text_document: TextDocumentIdentifier::new(uri()),
                    range: Range::new(pos, pos),
                    context: CodeActionContext::default(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                Encoding::Utf16,
            )
            .unwrap();
        let action = action_for_title(&actions, "Discard result");
        let fixed = apply_edits(
            source,
            &edits_for_uri(action.edit.as_ref().unwrap(), &uri()),
            Encoding::Utf16,
        );
        assert_eq!(fixed, "fn main() { let _ = make_node(); }");
        workspace.open(uri(), 2, fixed).unwrap();
        assert!(
            workspace
                .diagnostics(&uri(), Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|d| d.diagnostics.is_empty())
        );
    }

    // 3. UnknownMember typo -> `append`
    {
        let source = "fn main(items: array) { items.apend(1); }";
        let mut workspace = Workspace::new(ServerOptions::default());
        workspace.open(uri(), 1, source.into()).unwrap();
        let pos = position(source, "apend", false);
        let actions = workspace
            .quick_fixes(
                CodeActionParams {
                    text_document: TextDocumentIdentifier::new(uri()),
                    range: Range::new(pos, pos),
                    context: CodeActionContext::default(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                Encoding::Utf16,
            )
            .unwrap();
        let action = action_for_title(&actions, "Change member to `append`");
        let fixed = apply_edits(
            source,
            &edits_for_uri(action.edit.as_ref().unwrap(), &uri()),
            Encoding::Utf16,
        );
        assert_eq!(fixed, "fn main(items: array) { items.append(1); }");
        workspace.open(uri(), 2, fixed).unwrap();
        assert!(
            workspace
                .diagnostics(&uri(), Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|d| d.diagnostics.is_empty())
        );
    }

    // 4. UnknownName typo -> `counter`
    {
        let source = "fn main() { let counter = 1; couter; }";
        let mut workspace = Workspace::new(ServerOptions::default());
        workspace.open(uri(), 1, source.into()).unwrap();
        let pos = position(source, "couter", false);
        let actions = workspace
            .quick_fixes(
                CodeActionParams {
                    text_document: TextDocumentIdentifier::new(uri()),
                    range: Range::new(pos, pos),
                    context: CodeActionContext::default(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                Encoding::Utf16,
            )
            .unwrap();
        let action = action_for_title(&actions, "Change to `counter`");
        let fixed = apply_edits(
            source,
            &edits_for_uri(action.edit.as_ref().unwrap(), &uri()),
            Encoding::Utf16,
        );
        assert_eq!(fixed, "fn main() { let counter = 1; counter; }");
        workspace.open(uri(), 2, fixed).unwrap();
        assert!(
            workspace
                .diagnostics(&uri(), Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|d| d.diagnostics.is_empty())
        );
    }

    // 5. NonExhaustiveMatch -> add missing enum arms (unit + payload)
    {
        let source = r#"enum Menu { Back, Save, Load(slot: int) }
fn handle(choice: Menu) {
    match choice {
        Menu.Back => null,
    }
}"#;
        let mut workspace = Workspace::new(ServerOptions::default());
        workspace.open(uri(), 1, source.into()).unwrap();
        let pos = position(source, "match choice", false);
        let actions = workspace
            .quick_fixes(
                CodeActionParams {
                    text_document: TextDocumentIdentifier::new(uri()),
                    range: Range::new(pos, pos),
                    context: CodeActionContext::default(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                Encoding::Utf16,
            )
            .unwrap();
        let action = action_for_title(&actions, "Add missing match arms");
        let fixed = apply_edits(
            source,
            &edits_for_uri(action.edit.as_ref().unwrap(), &uri()),
            Encoding::Utf16,
        );
        assert!(fixed.contains("Menu.Save => null,"), "{fixed}");
        assert!(fixed.contains("Menu.Load { .. } => null,"), "{fixed}");
        workspace.open(uri(), 2, fixed).unwrap();
        assert!(
            workspace
                .diagnostics(&uri(), Encoding::Utf16)
                .unwrap()
                .iter()
                .all(|d| d.diagnostics.is_empty())
        );
    }
}

#[test]
fn server_advertises_and_dispatches_phase_3a_capabilities() {
    let (server, client) = Connection::memory();
    let thread = std::thread::spawn(|| run_connection(server, ServerOptions::default()).unwrap());

    client
        .sender
        .send(
            Request::new(
                1.into(),
                "initialize".into(),
                json!({
                    "capabilities": {
                        "workspace": { "workspaceEdit": { "documentChanges": true } },
                        "textDocument": {
                            "codeAction": {
                                "codeActionLiteralSupport": {
                                    "codeActionKind": { "valueSet": ["quickfix"] }
                                }
                            }
                        }
                    }
                }),
            )
            .into(),
        )
        .unwrap();
    let init = response(&client, 1).response_result.unwrap();
    let caps = &init["capabilities"];
    assert_eq!(caps["renameProvider"]["prepareProvider"], true);
    assert_eq!(caps["foldingRangeProvider"], true);
    assert_eq!(caps["workspaceSymbolProvider"], true);
    assert_eq!(caps["documentLinkProvider"]["resolveProvider"], false);
    assert_eq!(
        caps["codeActionProvider"]["codeActionKinds"],
        json!(["quickfix"])
    );

    client
        .sender
        .send(Notification::new("initialized".into(), json!({})).into())
        .unwrap();

    let source = "fn greet() {\n    let count = 1;\n    count = 2;\n}\n";
    client
        .sender
        .send(
            Notification::new(
                "textDocument/didOpen".into(),
                json!({
                    "textDocument": {
                        "uri": uri(),
                        "languageId": "aside",
                        "version": 1,
                        "text": source
                    }
                }),
            )
            .into(),
        )
        .unwrap();

    // foldingRange
    client
        .sender
        .send(
            Request::new(
                2.into(),
                "textDocument/foldingRange".into(),
                json!({ "textDocument": { "uri": uri() } }),
            )
            .into(),
        )
        .unwrap();
    let folds = response(&client, 2).response_result.unwrap();
    assert_eq!(folds.as_array().unwrap().len(), 1);
    assert_eq!(folds[0]["startLine"], 0);
    assert_eq!(folds[0]["endLine"], 2);

    // workspace/symbol
    client
        .sender
        .send(
            Request::new(
                3.into(),
                "workspace/symbol".into(),
                json!({ "query": "gr" }),
            )
            .into(),
        )
        .unwrap();
    let symbols = response(&client, 3).response_result.unwrap();
    assert_eq!(symbols[0]["name"], "greet");

    // prepareRename + rename
    let count_pos = position(source, "count = 1", false);
    client
        .sender
        .send(
            Request::new(
                4.into(),
                "textDocument/prepareRename".into(),
                json!({ "textDocument": { "uri": uri() }, "position": count_pos }),
            )
            .into(),
        )
        .unwrap();
    let prepared = response(&client, 4).response_result.unwrap();
    assert_eq!(prepared["placeholder"], "count");

    client
        .sender
        .send(
            Request::new(
                5.into(),
                "textDocument/rename".into(),
                json!({
                    "textDocument": { "uri": uri() },
                    "position": count_pos,
                    "newName": "total"
                }),
            )
            .into(),
        )
        .unwrap();
    let renamed = response(&client, 5).response_result.unwrap();
    assert_eq!(
        renamed["documentChanges"][0]["edits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // documentLink
    client
        .sender
        .send(
            Request::new(
                6.into(),
                "textDocument/documentLink".into(),
                json!({ "textDocument": { "uri": uri() } }),
            )
            .into(),
        )
        .unwrap();
    assert_eq!(response(&client, 6).response_result.unwrap(), json!([]));

    // codeAction (quickfix for ImmutableBinding)
    let assign_pos = position(source, "count = 2", false);
    client
        .sender
        .send(
            Request::new(
                7.into(),
                "textDocument/codeAction".into(),
                json!({
                    "textDocument": { "uri": uri() },
                    "range": { "start": assign_pos, "end": assign_pos },
                    "context": { "diagnostics": [], "only": ["quickfix"] }
                }),
            )
            .into(),
        )
        .unwrap();
    let actions = response(&client, 7).response_result.unwrap();
    assert!(
        actions[0]["title"]
            .as_str()
            .unwrap()
            .contains("Make `count` mutable"),
        "{actions:?}"
    );

    client
        .sender
        .send(Request::new(8.into(), "shutdown".into(), Value::Null).into())
        .unwrap();
    response(&client, 8);
    client
        .sender
        .send(Notification::new("exit".into(), Value::Null).into())
        .unwrap();
    thread.join().unwrap();
}
