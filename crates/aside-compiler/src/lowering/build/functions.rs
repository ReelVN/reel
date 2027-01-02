//! Allocate one body per selected function.
use super::*;

impl Lowerer<'_> {
    pub(super) fn prepare_functions(&mut self) -> Result<(), Box<Error>> {
        for f in self.m.functions() {
            if self.active[f.node.0 as usize] == 0 {
                self.b.push(&mut self.outputs, None)?;
                continue;
            }
            self.b.span = self.m.hir().node(f.node).span;
            if f.kind == h::FunctionKind::Async {
                return Err(self.b.error(
                    ErrorKind::Unsupported,
                    "async functions are not supported; Aside functions can await directly without the 'async' keyword",
                ));
            }
            let mut parameters = Vec::new();
            let mut rest = None;
            self.b.work(f.parameters.len() as u64)?;
            for p in &f.parameters {
                let symbol = &self.m.symbols()[p.symbol.0 as usize];
                let ty = p
                    .annotation
                    .map(|id| self.ty(id, 0))
                    .transpose()?
                    .unwrap_or(self.builtin(bc::BuiltinType::Any)?);
                self.contracts[p.symbol.0 as usize] = ty;
                let name = self.name(self.m.hir().name(symbol.name))?;
                let parameter = bc::Parameter {
                    name,
                    ty,
                    mutable: symbol.mutable,
                    default: p.default.map(|_| bc::ParameterDefault::Inline),
                };
                if p.rest {
                    self.b.record()?;
                    rest = Some(parameter);
                } else {
                    self.b.push(&mut parameters, parameter)?;
                }
            }
            let result = if matches!(
                self.m.hir().node(f.node).form,
                Form::Function {
                    result: Some(_),
                    ..
                }
            ) {
                self.ty(f.return_type, 0)?
            } else {
                self.builtin(bc::BuiltinType::Any)?
            };
            let context = if f.declared_context.derived && f.declared_context.init {
                return Err(self.b.error(
                    ErrorKind::Unsupported,
                    "functions cannot be declared as both derived and init",
                ));
            } else if f.declared_context.derived {
                bc::Context::Derived
            } else if f.declared_context.init {
                bc::Context::Init
            } else if f.declared_context.no_wait {
                bc::Context::NoWait
            } else {
                bc::Context::Ordinary
            };
            let signature = self.signature(parameters, result, context)?;
            self.package.signatures[signature.index()].rest = rest;
            let name = match self.m.hir().node(f.node).form {
                Form::Function {
                    name: Some(token), ..
                } => self.m.hir().name(token.name.expect("function name")),
                _ => "$closure",
            };
            let captures = self.captures(f)?;
            let output = self.empty_function(name, signature, context, captures)?;
            if f.kind == h::FunctionKind::Generator {
                self.package.functions[output.index()].kind = bc::FunctionKind::Generator;
            }
            self.b.push(&mut self.outputs, Some(output))?;
        }
        Ok(())
    }
}
