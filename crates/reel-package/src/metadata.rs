use super::{Error, ErrorKind::Metadata as Invalid, require};
use aside_vm::bytecode as bc;
use serde::{Deserialize, Serialize};

/// Function indices into the verified B01 directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    /// Initializer emitted by the project linker.
    pub initializer: u32,
    /// Selected story function. Module-only artifacts have no entry.
    pub game_entry: Option<u32>,
}

impl Metadata {
    pub(crate) fn validate(&self, program: &bc::VerifiedProgram) -> Result<(), Error> {
        let p = program.package();
        let function = |id: u32| {
            p.functions
                .get(id as usize)
                .ok_or_else(|| Error::new(Invalid, "entry function out of range"))
        };
        let init = function(self.initializer)?;
        let root = &p.modules[init.module.index()];
        require(
            root.initializer == Some(bc::FunctionId(self.initializer))
                && p.symbols[root.path.index()] == "aside::project"
                && !program.writes_linked_globals(),
            Invalid,
            "invalid project initializer",
        )?;
        if let Some(id) = self.game_entry {
            let entry = function(id)?;
            require(
                entry.kind == bc::FunctionKind::Plain
                    && entry.context == bc::Context::Ordinary
                    && entry.captures.is_empty()
                    && p.signatures[entry.signature.index()]
                        .parameters
                        .iter()
                        .all(|p| p.default.is_some()),
                Invalid,
                "story entry must be ordinary, capture-free and callable without arguments",
            )?;
        }
        Ok(())
    }
}
