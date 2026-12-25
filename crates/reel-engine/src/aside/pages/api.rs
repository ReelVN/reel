//! Source declarations for the native page and tab compositions.
use super::*;
use aside_vm::bytecode::Const;
use registry::{NativeContract, required};

pub(super) fn tab_factory_type() -> aside_compiler::semantic::TypeHint {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{named, nullable};
    nullable(TypeHint::Callable(
        vec![named("reel::types::TabItem")],
        Box::new(nullable(named("reel::types::Node"))),
    ))
}

impl StackMethod {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Ensure => "ensure",
            Self::Evict => "evict",
            Self::Select => "select",
        }
    }
}

aside_host::native_documentation! {
    /// Return the cached node for this key, or null before successful construction.
    const GET;
}
aside_host::native_documentation! {
    /// Return an owned Task that produces the page node. Concurrent calls for one
    /// key share one producer. Await cancellation detaches that consumer; cancelling
    /// the Task or retiring this stack cancels construction. Failed/cancelled builds
    /// settle all consumers; a later explicit ensure may retry. Hidden or detached
    /// ensures add no page-readiness gate; factories retain ordinary Task commit
    /// boundaries. Existing cached pages return their settled Task.
    const ENSURE;
}
aside_host::native_documentation! {
    /// Retire a cached inactive page and return true. Return false if it has not
    /// been built. Evicting the selected key raises a source-located state error.
    const EVICT;
}
aside_host::native_documentation! {
    /// Prepare a page and commit its key to the stack's writable value when ready.
    /// Returns an owned Task. A newer request supersedes this one, which then
    /// resolves to null. Selection and ensure share the same page producer.
    const SELECT;
}

const OBSERVE_LABEL: &str = "reel::tab_bar::observe_label";
pub(in crate::aside) fn bindings() -> impl Iterator<Item = registry::Binding> {
    use crate::aside::dispatch::Kind;
    use aside_host::ReplayPolicy::Pure;
    let method = |op: StackMethod, doc| (op.name(), Command::Method(op), doc);
    let stack = [
        method(StackMethod::Get, GET),
        method(StackMethod::Ensure, ENSURE),
        method(StackMethod::Evict, EVICT),
        ("produce", Command::Produce, ""),
        method(StackMethod::Select, SELECT),
        ("commit_selection", Command::CommitSelection, ""),
    ]
    .into_iter()
    .map(|(name, command, doc)| {
        let parameters = if matches!(command, Command::Method(_)) {
            vec![required("stack"), required("key")]
        } else {
            vec![required("request")]
        };
        let contract = NativeContract {
            effects: match command {
                Command::Method(StackMethod::Get) => Effects(Effects::ALLOCATE | Effects::HOST),
                Command::CommitSelection => registry::WAIT_COMMAND,
                _ => registry::COMMAND,
            },
            ..registry::stage_command(format!("reel::page_stack::{name}"), parameters)
        };
        registry::command(Kind::Pages(command), Pure, contract, doc)
    });
    let label = registry::stage_command(OBSERVE_LABEL, vec![required("output")]);
    stack.chain(std::iter::once(registry::command(
        Kind::Pages(Command::ObserveLabel),
        Pure,
        label,
        "",
    )))
}

pub(in crate::aside) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, nullable};
    let stack = "reel::types::PageStackNode";
    for (method, result) in [
        (StackMethod::Get, nullable(named("reel::types::Node"))),
        (StackMethod::Ensure, named("reel::types::Task")),
        (StackMethod::Select, named("reel::types::Task")),
        (StackMethod::Evict, TypeHint::Bool),
    ] {
        let method = method.name();
        let symbol = format!("reel::page_stack::{method}");
        api.refine(&symbol, result, &[("stack", named(stack))]);
        let member = Member::method(api.native(&symbol).clone().bound(method));
        api.types
            .iter_mut()
            .find(|ty| ty.name == stack)
            .unwrap()
            .members
            .push(member);
    }
    api.types.push(NamedType::new(
        "reel::types::TabItem",
        "Read-only observable tab content data.",
        vec![
            Member::field(
                "reel::types::TabItem",
                "key",
                TypeHint::Any,
                None,
                "Stable tab key.",
                None,
            ),
            Member::field(
                "reel::types::TabItem",
                "label",
                nullable(TypeHint::String),
                None,
                "Resolved observable label.",
                Some(Const::Null),
            ),
            Member::field(
                "reel::types::TabItem",
                "selected",
                TypeHint::Bool,
                None,
                "Whether this key is selected.",
                Some(Const::Bool(false)),
            ),
            Member::field(
                "reel::types::TabItem",
                "control",
                named("reel::types::RadioNode"),
                None,
                "Native option established before content construction; reuse its layout, appearance and interaction feedback.",
                None,
            ),
        ],
    ));
}
