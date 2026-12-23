//! Native and source import linkage.
use super::super::NativeLink;
use super::*;

impl Linkage<'_> {
    /// Both inputs follow HIR target order. Verify every link before looking
    /// up a native by ID, without allocating per-node or per-symbol tables.
    pub(in crate::lowering) fn validate_natives(
        &self,
        m: &h::AnalyzedModule,
        b: &mut Budget,
    ) -> Result<(), Box<Error>> {
        if self.natives.is_empty() {
            return Ok(());
        }
        b.work(self.natives.len() as u64 + m.external_bindings().len() as u64)?;
        let mut bindings = m.external_bindings().iter().peekable();
        let mut previous = None;
        for link in self.natives {
            b.span = link
                .target
                .span(m)
                .unwrap_or(m.hir().node(h::NodeId(0)).span);
            if let Some(previous) = previous {
                if previous == link.target {
                    return Err(b.error(ErrorKind::LinkContract, "duplicate native link target"));
                }
                if previous > link.target {
                    return Err(b.error(
                        ErrorKind::LinkContract,
                        "native links must follow AnalyzedModule::external_bindings() order",
                    ));
                }
            }
            previous = Some(link.target);
            let Some(package) = self
                .package
                .map(bc::VerifiedProgram::package)
                .filter(|p| link.native.index() < p.natives.len())
            else {
                return Err(b.error(
                    ErrorKind::MissingLink,
                    "native link has no trusted implementation",
                ));
            };
            while bindings
                .peek()
                .is_some_and(|binding| binding.target < link.target)
            {
                bindings.next();
            }
            let external = bindings
                .next()
                .filter(|binding| {
                    binding.target == link.target
                        && binding.kind == h::ExternalBindingKind::Reference
                })
                .ok_or_else(|| {
                    b.error(
                        ErrorKind::LinkContract,
                        "native link does not identify an analyzed executable reference",
                    )
                })?;
            check_native(link, external, package, b)?;
        }
        Ok(())
    }

    pub(in crate::lowering) fn native(
        &self,
        target: ExternalTarget,
        b: &mut Budget,
    ) -> Result<Option<bc::NativeId>, Box<Error>> {
        b.work(ExternalTarget::lookup_work(self.natives.len()) as u64)?;
        Ok(self
            .natives
            .binary_search_by_key(&target, |link| link.target)
            .ok()
            .map(|index| self.natives[index].native))
    }
}

pub(super) fn external<'a>(
    m: &'a h::AnalyzedModule,
    target: ExternalTarget,
    b: &mut Budget,
) -> Result<Option<&'a h::ExternalBinding>, Box<Error>> {
    b.work(ExternalTarget::lookup_work(m.external_bindings().len()) as u64)?;
    Ok(m.external_binding(target))
}

fn check_native(
    link: &NativeLink<'_>,
    external: &h::ExternalBinding,
    package: &bc::RuntimePackage,
    b: &mut Budget,
) -> Result<(), Box<Error>> {
    let native = &package.natives[link.native.index()];
    let reference = external.descriptor.reference.as_ref().ok_or_else(|| {
        b.error(
            ErrorKind::MissingLink,
            "analysis external binding has no canonical registration identity",
        )
    })?;
    if !b
        .compare(&reference.module, &link.reference.module)?
        .is_eq()
        || !b
            .compare(&reference.version, &link.reference.version)?
            .is_eq()
        || !match (&reference.export, &link.reference.export) {
            (Some(expected), Some(provided)) => b.compare(expected, provided)?.is_eq(),
            (None, None) => true,
            _ => false,
        }
    {
        return Err(b.error(
            ErrorKind::LinkContract,
            "native registration identity/version differs from analysis",
        ));
    }
    if external.descriptor.intrinsic == Some(crate::semantic::Intrinsic::Bind) {
        return Err(b.error(
            ErrorKind::LinkContract,
            "compiler intrinsic cannot be replaced with a native registration",
        ));
    }
    check_signature(
        external.descriptor.signature.as_ref(),
        link.source_signature,
        &package.signatures[native.signature.index()],
        package,
        b,
    )
}

fn check_signature(
    analyzed: Option<&crate::semantic::ExternalSignature>,
    source: Option<&crate::semantic::ExternalSignature>,
    abi: &bc::Signature,
    package: &bc::RuntimePackage,
    b: &mut Budget,
) -> Result<(), Box<Error>> {
    let Some(signature) = analyzed else {
        if source.is_some() {
            return Err(b.error(
                ErrorKind::LinkContract,
                "analysis omitted the trusted native source signature",
            ));
        }
        return Ok(());
    };
    if let Some(source) = source {
        if !source_signature_matches(signature, source, b)? {
            return Err(b.error(
                ErrorKind::LinkContract,
                "analysis differs from trusted native source signature",
            ));
        }
    } else if !signature.result_cases.is_empty() {
        return Err(b.error(
            ErrorKind::LinkContract,
            "conditional native source results require a trusted source declaration",
        ));
    }
    // Only a separately checked source signature may narrow an ABI 'any'.
    let type_matches = |hint: &crate::semantic::TypeHint, ty: bc::TypeId, b: &mut Budget| {
        if source.is_some()
            && package.types[ty.index()] == bc::TypeDef::Builtin(bc::BuiltinType::Any)
        {
            Ok(true)
        } else {
            hint_matches(hint, ty, package, b, 0)
        }
    };
    b.work(signature.parameters.len() as u64 + abi.parameters.len() as u64 + 1)?;
    if signature.parameters.len() != abi.parameters.len() + usize::from(abi.rest.is_some()) {
        return Err(b.error(
            ErrorKind::LinkContract,
            "analysis/native parameter count differs",
        ));
    }
    for (index, (parameter, actual)) in signature
        .parameters
        .iter()
        .zip(abi.parameters.iter().chain(&abi.rest))
        .enumerate()
    {
        if !b
            .compare(&parameter.name, &package.symbols[actual.name.index()])?
            .is_eq()
            || parameter.mutable != actual.mutable
            || parameter.default != actual.default.is_some()
            || parameter.rest != (index == abi.parameters.len())
            || !type_matches(&parameter.ty, actual.ty, b)?
        {
            return Err(b.error(
                ErrorKind::LinkContract,
                "analysis/native parameter contract differs",
            ));
        }
    }
    if !type_matches(&signature.result, abi.return_type, b)?
        || signature.effect == crate::semantic::CallEffect::NoWait
            && abi.effects.0 & bc::Effects::WAIT != 0
    {
        return Err(b.error(
            ErrorKind::LinkContract,
            "analysis/native return/effect contract differs",
        ));
    }
    Ok(())
}

impl Lowerer<'_> {
    pub(super) fn native(&mut self, node: h::NodeId) -> Result<Option<bc::NativeId>, Box<Error>> {
        self.b.work(1)?;
        if self.links.natives.is_empty() {
            return Ok(None);
        }
        let mut node = node;
        while let Form::Single { child } = self.m.hir().node(node).form {
            if self.m.hir().node(node).kind != H::Group {
                break;
            }
            self.b.work(1)?;
            node = child;
        }
        let symbol = self.m.facts()[node.0 as usize].symbol;
        let node_link = self.links.native(ExternalTarget::Node(node), &mut self.b)?;
        let symbol_link = if let Some(symbol) = symbol {
            self.links
                .native(ExternalTarget::Symbol(symbol), &mut self.b)?
        } else {
            None
        };
        if let (Some(a), Some(b)) = (node_link, symbol_link)
            && a != b
        {
            return Err(self
                .b
                .error(ErrorKind::LinkContract, "ambiguous native binding"));
        }
        Ok(node_link.or(symbol_link))
    }

    pub(super) fn global(
        &mut self,
        mut node: h::NodeId,
    ) -> Result<Option<super::super::project::GlobalTarget>, Box<Error>> {
        let Some(project) = self.project else {
            return Ok(None);
        };
        self.b.work(1)?;
        while let Form::Single { child } = self.m.hir().node(node).form {
            if self.m.hir().node(node).kind != H::Group {
                break;
            }
            self.b.work(1)?;
            node = child;
        }
        Ok(project.node(node).or_else(|| {
            self.m.facts()[node.0 as usize]
                .symbol
                .and_then(|s| project.symbol(s))
        }))
    }
    pub(super) fn check_imports(&mut self) -> Result<(), Box<Error>> {
        for import in self.m.imports() {
            self.b.span = self.m.hir().node(import.node).span;
            self.b.work(import.names.len() as u64)?;
            for &(_, symbol) in &import.names {
                let external = external(self.m, ExternalTarget::Symbol(symbol), &mut self.b)?
                    .ok_or_else(|| {
                        self.b.error(
                            ErrorKind::InvalidIr,
                            "import lacks retained external identity",
                        )
                    })?;
                // Type declarations and namespaces name compile-time entities.
                // Used native/source values retain their own executable links.
                if external.kind == h::ExternalBindingKind::Type
                    || external.descriptor.namespace.is_some()
                    || external.descriptor.intrinsic.is_some()
                    || external.descriptor.constant.is_some()
                {
                    continue;
                }
                let linked = self
                    .links
                    .native(ExternalTarget::Symbol(symbol), &mut self.b)?
                    .is_some()
                    || self.project.is_some_and(|p| p.symbol(symbol).is_some());
                if !linked {
                    return Err(self.b.error(
                        ErrorKind::MissingLink,
                        "import has no linked native or source binding",
                    ));
                }
            }
        }
        Ok(())
    }
}
