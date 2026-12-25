//! Native function values use VM-rooted callable registrations. Calls enter
//! the ordinary native frame directly, including defaults and host callbacks.
use super::*;

impl Lowerer<'_> {
    fn native_value(&mut self, native: bc::NativeId) -> Result<bc::FunctionId, Box<Error>> {
        self.b.work(1)?;
        if let Some(function) = self
            .links
            .package
            .and_then(|seed| seed.native_function(native))
        {
            return Ok(function);
        }
        // A seed can expose a direct-call registration without a callable.
        // Materialize a value only on first use and reuse it across modules.
        if self.generated.is_empty() {
            *self.generated = self.b.filled(self.package.natives.len(), None)?;
        }
        if let Some(function) = self.generated[native.index()] {
            return Ok(function);
        }
        let signature = self.package.natives[native.index()].signature;
        let mut source_map = Vec::new();
        self.b.push(
            &mut source_map,
            bc::SourceMapEntry {
                pc: bc::Pc(0),
                span: bc::SourceSpan {
                    file: self.source,
                    start: self.b.span.start().into(),
                    end: self.b.span.end().into(),
                },
            },
        )?;
        let f = bc::FunctionDef {
            module: self.module,
            name: self.package.natives[native.index()].symbol,
            kind: bc::FunctionKind::Native(native),
            signature,
            context: bc::Context::Ordinary,
            captures: Vec::new(),
            register_count: 0,
            bindings: Vec::new(),
            classes: Vec::new(),
            descriptors: Vec::new(),
            code: Vec::new(),
            regions: Vec::new(),
            source_map,
        };
        let function = bc::FunctionId(self.package.functions.len() as u32);
        self.b.push(&mut self.package.functions, f)?;
        self.generated[native.index()] = Some(function);
        Ok(function)
    }
}

impl FunctionBuilder<'_, '_> {
    pub(super) fn global_reference(
        &mut self,
        target: super::super::project::GlobalTarget,
        node: h::NodeId,
        demand: Demand,
    ) -> Result<bc::Reg, Box<Error>> {
        let descriptor = self.descriptor(bc::Descriptor::Global {
            module: target.module,
            global: target.global,
        })?;
        let output = self.destination(demand)?;
        self.op(
            bc::Opcode::GlobalRead,
            output.operand(),
            descriptor.0,
            0,
            node,
        )?;
        Ok(output)
    }
    pub(super) fn native_reference(
        &mut self,
        native: bc::NativeId,
        node: h::NodeId,
        demand: Demand,
    ) -> Result<bc::Reg, Box<Error>> {
        let function = self.l.native_value(native)?;
        let desc = self.descriptor(bc::Descriptor::Closure {
            function,
            captures: Vec::new(),
        })?;
        let output = self.destination(demand)?;
        self.op(bc::Opcode::MakeClosure, output.operand(), desc.0, 0, node)?;
        Ok(output)
    }
}
