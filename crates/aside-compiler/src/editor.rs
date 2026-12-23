//! Read-only semantic queries over recoverable source. These views cannot be lowered.
pub use crate::semantic::analysis::{
    ModuleReport as EditorAnalysis, recover_imports as imports,
    recover_interface as module_interface, recover_module as analyze,
};
pub use crate::semantic::link::{
    ProjectReport as EditorProjectAnalysis, recover_project as analyze_project,
};
use crate::{
    Diagnostic,
    hir::*,
    semantic::{SourceTypes, SymbolReference},
};

impl EditorProjectAnalysis {
    /// Iterate over queryable modules in canonical path order.
    pub fn modules(&self) -> impl Iterator<Item = EditorModule<'_>> {
        self.modules.iter().map(EditorModule)
    }

    /// Find the analyzed module by its canonical path.
    pub fn module(&self, path: &str) -> Option<EditorModule<'_>> {
        let index = self
            .modules
            .binary_search_by(|module| module.canonical_path().cmp(path))
            .ok()?;
        Some(EditorModule(&self.modules[index]))
    }
}

/// A read-only view of a source module, including partial facts after errors.
#[derive(Debug, Clone, Copy)]
pub struct EditorModule<'a>(&'a AnalyzedModule);
impl<'a> From<&'a AnalyzedModule> for EditorModule<'a> {
    fn from(module: &'a AnalyzedModule) -> Self {
        Self(module)
    }
}

impl EditorAnalysis {
    /// Borrow any facts retained from this parse.
    pub fn module(&self) -> Option<EditorModule<'_>> {
        self.module.as_ref().map(EditorModule)
    }
}

impl<'a> EditorModule<'a> {
    /// Reuse the compiler's bound source summaries, including imported records.
    pub fn source_types(self) -> &'a SourceTypes {
        self.0.source_types()
    }
    /// Format a resolved `TypeId` for editor display.
    pub fn display_type(self, ty: TypeId) -> impl std::fmt::Display + 'a {
        self.0.display_type(ty)
    }
    pub fn canonical_path(self) -> &'a str {
        self.0.canonical_path()
    }
    pub fn source_path(self) -> &'a str {
        self.0.source_path()
    }
    pub fn hir(self) -> &'a Hir {
        self.0.hir()
    }
    pub fn facts(self) -> &'a [NodeFacts] {
        self.0.facts()
    }
    pub fn types(self) -> &'a [Type] {
        self.0.types()
    }
    pub fn scopes(self) -> &'a [Scope] {
        self.0.scopes()
    }
    pub fn symbols(self) -> &'a [Symbol] {
        self.0.symbols()
    }
    pub fn functions(self) -> &'a [Function] {
        self.0.functions()
    }
    pub fn imports(self) -> &'a [Import] {
        self.0.imports()
    }
    pub fn exports(self) -> &'a [SymbolId] {
        self.0.exports()
    }
    pub fn external_bindings(self) -> &'a [ExternalBinding] {
        self.0.external_bindings()
    }
    /// Find one binding without scanning the recoverable module's other entries.
    pub fn external_binding(self, target: ExternalTarget) -> Option<&'a ExternalBinding> {
        self.0.external_binding(target)
    }
    /// Resolve the external host symbol reference for a CST/HIR node, if any.
    pub fn canonical_reference(self, node: NodeId) -> Option<&'a SymbolReference> {
        self.0.canonical_reference(node)
    }
    /// Apply compile-time branch conditions without lowering the module.
    pub fn selected_branches(self) -> Option<crate::lowering::BranchSelection> {
        crate::lowering::select_branches(self.0, Default::default()).ok()
    }
    /// Check source-level logical continuation markers using the compiler's
    /// placement and literal-key validation.
    pub fn resume_diagnostic(self) -> Option<Diagnostic> {
        let error = crate::lowering::check_resume_source(self.0).err()?;
        Some(Diagnostic {
            code: crate::DiagnosticCode::InvalidCall,
            severity: crate::Severity::Error,
            range: error.span,
            message: error.detail,
            related: Vec::new(),
            fix: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::{AnalysisLimits, AnalysisOptions, ImportKind, NoModules, SourceModule};
    #[test]
    fn unfinished_grouped_paths_discover_editor_modules() {
        for (source, path) in [
            ("use local::api::{};", vec!["local", "api"]),
            ("use local::{api::{ ", vec!["local", "api"]),
            ("use local::{api::", vec!["local", "api"]),
            (
                "use local::{api:: /* choose an export */ };",
                vec!["local", "api"],
            ),
        ] {
            let parsed = crate::parse(source).unwrap();
            let hints = imports(&parsed, "main", AnalysisLimits::default()).unwrap();
            assert_eq!(hints.len(), 1);
            assert_eq!(hints[0].0.path, path);
            assert_eq!(hints[0].0.kind, ImportKind::NamespaceOrSymbol);
        }
        let complete = crate::parse("use local::{api::show};").unwrap();
        let requests = imports(&complete, "main", AnalysisLimits::default()).unwrap();
        assert_eq!(requests[0].0.path, ["local", "api", "show"]);
        assert_eq!(requests[0].0.kind, ImportKind::Symbol);
        let source = "use local::api::{}; fn main(){}";
        let strict =
            crate::semantic::discover_imports(source, "main", AnalysisLimits::default()).unwrap();
        assert!(strict.requests.is_empty());
        let module = crate::analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
            .unwrap()
            .into_module()
            .unwrap();
        assert!(module.imports().is_empty());
    }
    #[test]
    fn duplicate_module_uses_the_accepted_inputs_parse_and_source_path() {
        let parsed = [
            ("current.aside", "fn current() {}"),
            ("duplicate.aside", "fn duplicate() {}"),
        ]
        .map(|(path, source)| (path, crate::parse(source).unwrap()));
        let inputs = parsed.each_ref().map(|(path, parsed)| SourceModule {
            canonical_path: "main".into(),
            source_path: Some((*path).into()),
            version: "1".into(),
            source: parsed,
        });
        let project =
            analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
        assert_eq!(project.diagnostics.len(), 1);
        let module = project.modules().next().unwrap();
        assert_eq!(module.source_path(), "current.aside");
        assert!(
            module
                .symbols()
                .iter()
                .any(|symbol| module.hir().name(symbol.name) == "current")
        );
    }

    #[test]
    fn partial_editor_facts_do_not_admit_invalid_executable_modules() {
        for source in [
            "fn main(){let local=1; missing; local}",
            "fn main(){let local=1; local. }",
        ] {
            let parsed = crate::parse(source).unwrap();
            let options = AnalysisOptions::default();
            assert!(
                crate::analyze(&parsed, &options, &mut NoModules)
                    .into_module()
                    .is_err()
            );
            let editor = analyze(&parsed, &options, &mut NoModules);
            assert!(!editor.diagnostics.is_empty());
            let module = editor
                .module()
                .expect("unaffected declarations remain queryable");
            assert!(
                module
                    .symbols()
                    .iter()
                    .any(|symbol| module.hir().name(symbol.name) == "local")
            );
            let project = analyze_project(
                &[SourceModule {
                    canonical_path: "main".into(),
                    source_path: None,
                    version: "1".into(),
                    source: &parsed,
                }],
                &options,
                &mut NoModules,
            )
            .unwrap();
            assert!(!project.diagnostics.is_empty());
            assert_eq!(project.modules().count(), 1);
        }
        assert!(
            crate::analyze_module(
                "fn main(){let local=1; local}",
                &AnalysisOptions::default(),
                &mut NoModules
            )
            .unwrap()
            .is_ok()
        );
    }
}
