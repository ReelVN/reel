use super::*;
use reel_ui::stage::NodeKind;

fn has_caption(vm: &Session, caption: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|node| matches!(&node.kind, NodeKind::Text(text) if &**text == caption))
}

#[test]
fn language_change_updates_ui_and_substitutes_each_argument_once() {
    let mut vm = models::prepared(
        r#"fn opening() {
        stage.replace(column {
            text(value: derive(|| tr("Hello {name}", id: "greet", params: {name: "{num}", num: 2})));
            text(value: derive(|| "[" + tr("phonetic") + tr("untranslated") + "]"));
            button("Switch", on_click: || localization.set_locale("zh-CN"));
        });
        narrator("ready");
    }"#,
    );
    let mut tables = crate::localization::Tables::default();
    let bytes = r#"["greet","{num}次，你好{name}"]
["Hello {name}","错"]
["phonetic",null]
["untranslated",""]"#
        .as_bytes();
    let mut feed = tables.index(
        "tl/zh.jsonl",
        bytes.len() as u64,
        std::sync::Arc::new(|_, _| unreachable!()),
    );
    for chunk in bytes.chunks(7) {
        feed(chunk).unwrap();
    }
    drop(feed);
    vm.set_translations(tables.into(), "en");
    models::drive(&mut vm, true);
    assert!(has_caption(&vm, "Hello {num}"));
    let button = stage_driver::button(&vm, "Switch");
    assert!(vm.click(button).unwrap());
    models::drive(&mut vm, true);
    assert!(has_caption(&vm, "2次，你好{num}"));
    assert!(has_caption(&vm, "[untranslated]"));
}

#[test]
fn paged_choices_resume_at_the_requested_label_and_return_the_original_key() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mut data = b"[\"a\",\"Left\"]\n[\"b\",\"Right\"]\n[\"note\",null]\n".to_vec();
    data.resize((2 << 20) + 1, b' ');
    let mut tables = crate::localization::Tables::default();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let file = Arc::new(data);
    let source = file.clone();
    let read = move |at: u64, len| {
        if count.fetch_add(1, Ordering::Relaxed) % 2 == 0 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        Ok(source[at as usize..at as usize + len].to_vec())
    };
    tables.index("tl/en.txt", file.len() as u64, Arc::new(read))(&file).unwrap();
    let mut vm = models::prepared(
        r#"fn opening() {
        if tr("note") != "" { throw "blank translation lost"; }
        let key = choose([{key:"a",label:"Go"}, {key:"b",label:"Go"}]);
        if key != "b" { throw "changed key"; }
    }"#,
    );
    vm.set_translations(tables.into(), "en");
    for _ in 0..100 {
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 32,
            locale: "en",
        };
        match vm.step(run, || 0).unwrap() {
            Progress::Interaction(_) => {
                let Some(crate::InteractionView::Choice(c)) = vm.reader().view().interaction else {
                    panic!()
                };
                assert_eq!(
                    [c.options()[0].label(), c.options()[1].label()],
                    ["Left", "Right"]
                );
                let action = InputAction::Select(c.options()[1].id().clone());
                vm.step(
                    Step::Read {
                        owner: vm.reader().root_owner(),
                        action,
                    },
                    || 0,
                )
                .unwrap();
            }
            Progress::Finished => {
                assert_eq!(reads.load(Ordering::Relaxed), 6);
                return;
            }
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            _ => {}
        }
    }
    panic!("translation range did not resume");
}
