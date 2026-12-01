use super::*;
use reel_ui::stage::NodeKind;

#[test]
fn text_spacing_updates_from_source_and_asb() {
    let code = r#"fn main() {
    game.configure(title: "Text spacing", width: 960, height: 640, fonts: "fonts/body.ttf");
    let style = model({ letters: 2, words: -2, entry: "make some space" });
    stage.replace(
        column(x: 60, y: 60, width: 840, gap: 24) {
            text("CHAPTER ONE", font_size: 32, letter_spacing: bind(style.letters));
            text("made with love", font_size: 28, word_spacing: bind(style.words));
            text(
                rich("One [b]shared[/b] text style."), width: 360,
                letter_spacing: bind(style.letters), word_spacing: bind(style.words)
            );
            text_input(
                value: bind(style.entry), width: 600, letter_spacing: bind(style.letters),
                word_spacing: bind(style.words)
            );
            row(gap: 12) {
                button(
                    "Tighter",
                    on_click: || {
                        style.letters -= 0.5;
                    },
                    letter_spacing: bind(style.letters)
                );
                button(
                    "Wider",
                    on_click: || {
                        style.letters += 0.5;
                    },
                    letter_spacing: bind(style.letters)
                );
                button(
                    "Reset",
                    on_click: || {
                        style.letters = 0;
                        style.words = 0;
                    }
                );
            };
        }
    );
}
"#
    .replace("fn main()", "fn opening()");
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(&code, encoded);
        models::drive(&mut vm, &mut session, true);
        let title = vm
            .stage()
            .nodes()
            .find(
                |node| matches!(&node.kind, NodeKind::Text(text) if *text == "CHAPTER ONE".into()),
            )
            .unwrap()
            .id;
        let tighter = vm
            .stage()
            .nodes()
            .find(|node| matches!(&node.kind, NodeKind::Button { label: Some(label), .. } if label == "Tighter"))
            .unwrap()
            .id;
        assert_eq!(vm.stage().node(title).unwrap().props.letter_spacing, 2.);
        assert!(vm.click(&mut session, tighter).unwrap());
        models::drive(&mut vm, &mut session, true);
        assert_eq!(vm.stage().node(title).unwrap().props.letter_spacing, 1.5);
    }
}

#[test]
fn text_spacing_validates_bindings_from_source_and_asb() {
    let code = r#"
    use std::math::{sqrt, exp};
    fn opening() {
        let state = model({letter: -2, word: 6});
        let defaulted = text("default");
        if defaulted.letter_spacing != 0 || defaulted.word_spacing != 0 { throw "defaults"; }
        let direct = text("direct", letter_spacing: -2, word_spacing: 6);
        let mut rejected = 0;
        for invalid in [null, true, "wide", 1e300, -1e300, sqrt(-1), exp(1000)] {
            try { direct.letter_spacing = invalid; } catch e { rejected += 1; }
            try { direct.word_spacing = invalid; } catch e { rejected += 1; }
            try { let _ = text("invalid", letter_spacing: invalid); } catch e { rejected += 1; }
            try { let _ = text("invalid", word_spacing: invalid); } catch e { rejected += 1; }
        }
        let bound = text("bound", letter_spacing: bind(state.letter), word_spacing: bind(state.word));
        let derived = text("derived", letter_spacing: derive(|| state.letter), word_spacing: derive(|| state.word));
        try { state.letter = 1e300; } catch e { rejected += 1; }
        try { state.word = null; } catch e { rejected += 1; }
        if rejected != 30 || state.letter != -2 || state.word != 6 ||
            direct.letter_spacing != -2 || direct.word_spacing != 6 { throw "validation changed values"; }
        stage.replace(column() {
            defaulted; direct; bound; derived;
            text_input(value: "A A", letter_spacing: bind(state.letter), word_spacing: bind(state.word));
            button("change", letter_spacing: derive(|| state.letter), word_spacing: derive(|| state.word),
                on_click: |event| {
                    state.letter = if state.letter == -2 { 3.25 } else { -2 };
                    state.word = if state.word == 6 { -4.5 } else { 6 };
                    direct.letter_spacing = state.letter;
                    direct.word_spacing = state.word;
                });
        });
        narrator("ready");
    }
    "#;
    let assert_spacing = |vm: &SessionVm, expected: (f64, f64)| {
        for node in vm.stage().nodes() {
            let expected = match &node.kind {
                NodeKind::Text(text) if *text == "default".into() => (0., 0.),
                NodeKind::Text(_) | NodeKind::TextInput { .. } | NodeKind::Button { .. } => {
                    expected
                }
                _ => continue,
            };
            assert_eq!(
                (node.props.letter_spacing, node.props.word_spacing),
                expected,
                "{:?}",
                node.kind
            );
        }
    };
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, true);
        assert_spacing(&vm, (-2., 6.));
        let button = vm
            .stage()
            .nodes()
            .find(|node| matches!(&node.kind, NodeKind::Button { .. }))
            .unwrap()
            .id;
        for expected in [(3.25, -4.5), (-2., 6.)] {
            assert!(vm.click(&mut session, button).unwrap());
            models::drive(&mut vm, &mut session, true);
            assert_spacing(&vm, expected);
        }
    }
}
