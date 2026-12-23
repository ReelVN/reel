//! Canonical effect definitions, bounded typed admission and linked function lookup.
use aside_vm::bytecode as bc;
use reel_ui::stage::effect::{
    EffectNode, EffectNodeId as Id, EffectParameter, EffectProgram, EffectTextureParameter,
    EffectType as Ty, EffectValue as Constant,
};
use serde::{
    Deserialize,
    de::{self, DeserializeSeed, SeqAccess, Visitor},
};
use std::sync::Arc;
use std::{fmt, marker::PhantomData};

const MAGIC: &[u8; 8] = b"REELFXD1";
pub use reel_ui::stage::effect::EffectDefinitionId;

/// One immutable, validated definition. Identity includes parameter names/defaults.
#[derive(Debug)]
pub struct EffectDefinition {
    /// Digest of the canonical encoded program.
    pub id: EffectDefinitionId,
    /// Portable expression graph shared by all uses of this definition.
    pub program: Arc<EffectProgram>,
}
impl EffectDefinition {
    /// Definition and program capacity, including both shared Arc headers.
    pub fn storage_bytes(&self) -> usize {
        size_of::<Self>() + 2 * size_of::<usize>() + self.program.storage_bytes()
    }
}

/// Package-local function lookup. GPU artifacts and live values are separate owners.
#[derive(Debug, Default)]
pub struct EffectProducts {
    definitions: Vec<Arc<EffectDefinition>>,
    bindings: Vec<EffectBinding>,
}

/// One use of a definition in the original order of the encoded table.
#[derive(Debug)]
pub struct EncodedEffectBinding {
    /// Function owning the use in the verified bytecode.
    pub function: bc::FunctionId,
    /// Zero-based index before definitions are sorted by content identity.
    pub definition_index: u32,
    /// Encoded mask construction, absent for a direct effect function.
    pub mask_key: Option<Vec<u8>>,
}

/// A linked effect use. Multiple functions or templates may share one definition.
#[derive(Debug)]
pub struct EffectBinding {
    /// Function owning the use in the verified bytecode.
    pub function: bc::FunctionId,
    /// Validated program also retained by the definition table.
    pub definition: Arc<EffectDefinition>,
    /// Static mask construction, absent for a direct effect function.
    pub mask: Option<Arc<reel_ui::stage::MaskProgram>>,
    origin: EffectOrigin,
}

impl EffectBinding {
    // A function has at most one direct binding, followed by its mask templates.
    fn order_key(&self) -> (bc::FunctionId, bool) {
        (self.function, self.mask.is_some())
    }

    // The tables cover the inline record, and the definition is charged once.
    fn storage_bytes(&self) -> usize {
        self.origin.storage_bytes()
            + self.mask.as_ref().map_or(0, |mask| {
                let shared_headers = (1 + mask.sources().len()) * 2 * size_of::<usize>();
                mask.storage_bytes() + shared_headers
            })
    }
}

/// Function-level diagnostic data reconstructed from ordinary bytecode metadata.
/// It is separate from definition identity and is absent from the effect wire data.
#[derive(Debug)]
pub struct EffectOrigin {
    pub function: Arc<str>,
    /// Debug source location; release packages retain the function name alone.
    pub location: Option<EffectLocation>,
}
#[derive(Debug)]
pub struct EffectLocation {
    pub file: Arc<str>,
    pub line: usize,
    pub column: usize,
}
impl EffectOrigin {
    fn from_function(program: &bc::VerifiedProgram, function: bc::FunctionId) -> Self {
        let package = program.package();
        let code = &package.functions[function.index()];
        let module = &package.modules[code.module.index()];
        let name = format!(
            "{}::{}",
            package.symbols[module.path.index()],
            package.symbols[code.name.index()]
        );
        let location = code.source_map.iter().next().and_then(|entry| {
            let source = &package.sources[entry.span.file.index()];
            let prefix = source.text.get(..entry.span.start as usize)?;
            Some(EffectLocation {
                file: package.symbols[source.path.index()].as_str().into(),
                line: prefix.bytes().filter(|&byte| byte == b'\n').count() + 1,
                column: prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
            })
        });
        Self {
            function: name.into(),
            location,
        }
    }
    fn storage_bytes(&self) -> usize {
        self.function.len()
            + 2 * size_of::<usize>()
            + self
                .location
                .as_ref()
                .map_or(0, |location| location.file.len() + 2 * size_of::<usize>())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Rejection before a malformed or over-budget effect enters the session.
pub struct EffectProductError(pub String);
impl fmt::Display for EffectProductError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for EffectProductError {}

/// Decode allowances use the host's byte/storage admission, not a fixed graph cap.
#[derive(Clone, Copy, Debug)]
pub struct EffectLoadLimits {
    /// Encoded bytes across all admitted definitions.
    pub bytes: usize,
    /// Decode and linking storage, including retained tables, programs and bindings.
    pub storage_bytes: usize,
    /// Maximum nodes in one definition, also bounded by its encoded length.
    pub nodes: usize,
    /// Maximum parameters in one definition, also bounded by its encoded length.
    pub parameters: usize,
}
impl Default for EffectLoadLimits {
    fn default() -> Self {
        Self {
            bytes: isize::MAX as usize,
            storage_bytes: isize::MAX as usize,
            nodes: u32::MAX as usize,
            parameters: u32::MAX as usize,
        }
    }
}

impl EffectProducts {
    /// Resolve a real function from this package without executing its body.
    pub fn get(&self, function: bc::FunctionId) -> Option<&Arc<EffectDefinition>> {
        let index = self
            .bindings
            .binary_search_by_key(&(function, false), EffectBinding::order_key)
            .ok()?;
        Some(&self.bindings[index].definition)
    }
    /// Definitions in lexicographic content-id order, shared by every binding.
    pub fn definitions(&self) -> impl ExactSizeIterator<Item = &Arc<EffectDefinition>> {
        self.definitions.iter()
    }
    /// Linked functions and mask templates in function ID order.
    pub fn bindings(&self) -> impl ExactSizeIterator<Item = &EffectBinding> {
        self.bindings.iter()
    }
    /// Resolve a construction once. Animation revisions retain the chosen definition.
    pub fn mask_definition(
        &self,
        mask: &reel_ui::stage::MaskProgram,
    ) -> Option<&Arc<EffectDefinition>> {
        Some(&self.mask_binding(mask)?.definition)
    }

    fn mask_binding(&self, mask: &reel_ui::stage::MaskProgram) -> Option<&EffectBinding> {
        self.bindings.iter().find(|binding| {
            binding.mask.as_ref().is_some_and(|template| {
                template.operations() == mask.operations()
                    && template.sources().len() == mask.sources().len()
            })
        })
    }
    /// Resolve a definition already retained by an accepted mask instance.
    pub fn by_id(&self, id: EffectDefinitionId) -> Option<&Arc<EffectDefinition>> {
        self.definitions
            .binary_search_by_key(&id, |definition| definition.id)
            .ok()
            .map(|index| &self.definitions[index])
    }

    /// Whether this source/package has no compiled effect functions.
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Source or release function identity for an offline compiler diagnostic.
    pub fn origin(&self, definition: EffectDefinitionId) -> Option<&EffectOrigin> {
        self.bindings
            .iter()
            .find(|binding| binding.definition.id == definition)
            .map(|binding| &binding.origin)
    }

    /// Retained structural capacities, including the shared Arc control blocks.
    /// A runtime owner holds this charge for the lifetime of the shared products.
    pub fn storage_bytes(&self) -> usize {
        self.table_storage_bytes()
            + self
                .definitions
                .iter()
                .map(|definition| definition.storage_bytes())
                .sum::<usize>()
    }

    // Admitted definitions carry separate tickets so they can outlive this table.
    pub(in crate::aside) fn table_storage_bytes(&self) -> usize {
        size_of::<Self>()
            + 2 * size_of::<usize>()
            + self.definitions.capacity() * size_of::<Arc<EffectDefinition>>()
            + self.bindings.capacity() * size_of::<EffectBinding>()
            + self
                .bindings
                .iter()
                .map(EffectBinding::storage_bytes)
                .sum::<usize>()
    }
}

#[cfg(feature = "authoring")]
impl EffectProducts {
    pub(super) fn insert(
        &mut self,
        code: &bc::VerifiedProgram,
        function: bc::FunctionId,
        program: Arc<EffectProgram>,
        mask: Option<Arc<reel_ui::stage::MaskProgram>>,
    ) -> Result<(), EffectProductError> {
        if mask.is_none() && self.get(function).is_some() {
            return Err(EffectProductError(
                "duplicate effect function binding".into(),
            ));
        }
        if mask
            .as_ref()
            .is_some_and(|mask| self.mask_binding(mask).is_some())
        {
            return Ok(());
        }
        let id = *blake3::hash(&encode_definition(&program)?).as_bytes();
        self.bindings
            .try_reserve(1)
            .map_err(|error| EffectProductError(error.to_string()))?;
        let definition = match self
            .definitions
            .binary_search_by_key(&id, |definition| definition.id)
        {
            Ok(index) => self.definitions[index].clone(),
            Err(index) => {
                self.definitions
                    .try_reserve(1)
                    .map_err(|error| EffectProductError(error.to_string()))?;
                let definition = Arc::new(EffectDefinition { id, program });
                self.definitions.insert(index, definition.clone());
                definition
            }
        };
        let binding = EffectBinding {
            function,
            definition,
            origin: EffectOrigin::from_function(code, function),
            mask,
        };
        let index = self
            .bindings
            .partition_point(|other| other.order_key() <= binding.order_key());
        self.bindings.insert(index, binding);
        Ok(())
    }
}

impl EffectLoadLimits {
    fn charge(&mut self, bytes: usize) -> Result<(), EffectProductError> {
        self.storage_bytes = self
            .storage_bytes
            .checked_sub(bytes)
            .ok_or_else(|| EffectProductError("effect products storage budget exceeded".into()))?;
        Ok(())
    }

    fn table<T>(&mut self, count: usize) -> Result<Vec<T>, EffectProductError> {
        let bytes = count
            .checked_mul(size_of::<T>())
            .ok_or_else(|| EffectProductError("effect table storage overflow".into()))?;
        self.charge(bytes)?;
        let mut table = Vec::<T>::new();
        table
            .try_reserve_exact(count)
            .map_err(|error| EffectProductError(error.to_string()))?;
        self.charge((table.capacity() - count) * size_of::<T>())?;
        Ok(table)
    }
}

impl EffectProducts {
    /// Validate opaque definition bytes and link each use by its original table index.
    /// The container owns wire digests and module declarations. The engine derives
    /// identity from the admitted bytes and resolves owners from verified bytecode.
    pub fn decode(
        program: &bc::VerifiedProgram,
        definitions: impl IntoIterator<Item = Vec<u8>, IntoIter: ExactSizeIterator>,
        bindings: impl IntoIterator<Item = EncodedEffectBinding, IntoIter: ExactSizeIterator>,
        mut limits: EffectLoadLimits,
    ) -> Result<Self, EffectProductError> {
        let definitions = definitions.into_iter();
        let bindings = bindings.into_iter();
        if definitions.len() > limits.bytes / MAGIC.len() {
            return Err(EffectProductError(
                "effect definition byte budget exceeded".into(),
            ));
        }
        if definitions.len() == 0 && bindings.len() != 0 {
            return Err(EffectProductError(
                "effect definition index out of range".into(),
            ));
        }
        if definitions.len() > bindings.len() {
            return Err(EffectProductError("unbound effect definition".into()));
        }
        let mut products = Self::default();
        limits.charge(products.table_storage_bytes())?;
        products.definitions = limits.table(definitions.len())?;
        for bytes in definitions {
            let program = decode_definition(&bytes, limits)?;
            limits.bytes -= bytes.len();
            let definition = EffectDefinition {
                id: *blake3::hash(&bytes).as_bytes(),
                program,
            };
            limits.charge(definition.storage_bytes())?;
            products.definitions.push(Arc::new(definition));
        }
        products.bindings = limits.table(bindings.len())?;
        let mut used = limits.table(products.definitions.len())?;
        used.resize(products.definitions.len(), false);
        for binding in bindings {
            let index = binding.definition_index as usize;
            let definition = products
                .definitions
                .get(index)
                .ok_or_else(|| EffectProductError("effect definition index out of range".into()))?;
            used[index] = true;
            let binding = binding.link(program, definition)?;
            limits.charge(binding.storage_bytes())?;
            products.bindings.push(binding);
        }
        if used.contains(&false) {
            return Err(EffectProductError("unbound effect definition".into()));
        }
        // Only the shared references survive linking, so sorting here cannot
        // change which definition an encoded index selected.
        products
            .definitions
            .sort_unstable_by_key(|definition| definition.id);
        if products
            .definitions
            .windows(2)
            .any(|pair| pair[0].id == pair[1].id)
        {
            return Err(EffectProductError("duplicate effect definition".into()));
        }
        products
            .bindings
            .sort_unstable_by_key(EffectBinding::order_key);
        if products
            .bindings
            .windows(2)
            .any(|pair| pair[0].function == pair[1].function && pair[1].mask.is_none())
        {
            return Err(EffectProductError(
                "duplicate effect function binding".into(),
            ));
        }
        Ok(products)
    }
}

impl EncodedEffectBinding {
    fn link(
        self,
        program: &bc::VerifiedProgram,
        definition: &Arc<EffectDefinition>,
    ) -> Result<EffectBinding, EffectProductError> {
        let package = program.package();
        let code = package
            .functions
            .get(self.function.index())
            .ok_or_else(|| EffectProductError("effect function out of range".into()))?;
        let mask = self
            .mask_key
            .as_deref()
            .map(decode_mask_template)
            .transpose()?;
        if let Some(mask) = &mask {
            let lowered = reel_ui::stage::effect::lower_mask(mask)
                .ok_or_else(|| EffectProductError("unsupported static mask template".into()))?;
            if lowered.as_ref() != definition.program.as_ref() {
                return Err(EffectProductError(
                    "mask template differs from its compiled definition".into(),
                ));
            }
        } else {
            if code.kind != bc::FunctionKind::Plain || !code.captures.is_empty() {
                return Err(EffectProductError(
                    "effect function must be plain and unbound".into(),
                ));
            }
            let signature = &package.signatures[code.signature.index()];
            validate_signature(package, signature, &definition.program)?;
        }
        Ok(EffectBinding {
            function: self.function,
            definition: definition.clone(),
            origin: EffectOrigin::from_function(program, self.function),
            mask,
        })
    }
}

fn validate_signature(
    package: &bc::RuntimePackage,
    signature: &bc::Signature,
    effect: &EffectProgram,
) -> Result<(), EffectProductError> {
    if signature.rest.is_some()
        || signature.parameters.len() != effect.parameters().len() + effect.textures().len() + 1
    {
        return Err(EffectProductError(
            "effect parameter count differs from its function".into(),
        ));
    }
    let mut numeric = effect.parameters().iter();
    let mut textures = effect.textures().iter().peekable();
    for parameter in signature.parameters.iter().skip(1) {
        let name = package.symbols[parameter.name.index()].as_str();
        let valid = if textures
            .next_if(|texture| texture.name.as_ref() == name)
            .is_some()
        {
            parameter.default.is_none()
                && matches!(&package.types[parameter.ty.index()], bc::TypeDef::Named { name, .. } if matches!(package.symbols[name.index()].as_str(), "Texture" | "reel::types::Texture"))
        } else {
            numeric.next().is_some_and(|effect| {
                name == effect.name.as_ref()
                    && matches_type(package, parameter.ty, effect.ty)
                    && parameter.default.is_some() == effect.default.is_some()
            })
        };
        if !valid {
            return Err(EffectProductError(
                "effect parameter schema differs from its function".into(),
            ));
        }
    }
    let output = effect.nodes()[effect.output().0 as usize].ty;
    if package.types[signature.return_type.index()] != bc::TypeDef::Builtin(bc::BuiltinType::Any)
        && !matches_type(package, signature.return_type, output)
    {
        return Err(EffectProductError(
            "effect output differs from its function".into(),
        ));
    }
    Ok(())
}

fn matches_type(package: &bc::RuntimePackage, ty: bc::TypeId, effect: Ty) -> bool {
    let scalar =
        |ty: bc::TypeId, builtin| package.types[ty.index()] == bc::TypeDef::Builtin(builtin);
    match effect {
        Ty::Bool => scalar(ty, bc::BuiltinType::Bool),
        Ty::Float => scalar(ty, bc::BuiltinType::Float),
        Ty::Vec2 | Ty::Vec3 | Ty::Vec4 => {
            let bc::TypeDef::Tuple(lanes) = &package.types[ty.index()] else {
                return false;
            };
            let expected = match effect {
                Ty::Vec2 => 2,
                Ty::Vec3 => 3,
                _ => 4,
            };
            lanes.len() == expected
                && lanes
                    .iter()
                    .all(|lane| scalar(*lane, bc::BuiltinType::Float))
        }
    }
}

/// Canonical key for one existing mask topology, independent of asset paths.
pub fn encode_mask_template(
    mask: &reel_ui::stage::MaskProgram,
) -> Result<Vec<u8>, EffectProductError> {
    postcard::to_allocvec(&(mask.operations(), mask.sources().len() as u32))
        .map_err(|error| EffectProductError(error.to_string()))
}
fn decode_mask_template(
    bytes: &[u8],
) -> Result<Arc<reel_ui::stage::MaskProgram>, EffectProductError> {
    struct Key;
    impl<'de> Visitor<'de> for Key {
        type Value = Arc<reel_ui::stage::MaskProgram>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded mask template")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut storage = 32 * size_of::<reel_ui::stage::MaskOp>();
            let operations = seq
                .next_element_seed(VectorSeed {
                    count: 32,
                    storage: &mut storage,
                    marker: PhantomData,
                })?
                .ok_or_else(|| de::Error::custom("missing mask operations"))?;
            let images: u32 = seq
                .next_element()?
                .ok_or_else(|| de::Error::custom("missing mask image count"))?;
            if images > 4 {
                return Err(de::Error::custom(
                    "mask template image count exceeds supported capacity",
                ));
            }
            reel_ui::stage::MaskProgram::new(
                operations,
                (0..images)
                    .map(|i| Arc::from(format!("image_{i}")))
                    .collect(),
            )
            .map_err(de::Error::custom)
        }
    }
    let mut de = postcard::Deserializer::from_bytes(bytes);
    let mask = de::Deserializer::deserialize_tuple(&mut de, 2, Key)
        .map_err(|e| EffectProductError(e.to_string()))?;
    if !de
        .finalize()
        .map_err(|e| EffectProductError(e.to_string()))?
        .is_empty()
    {
        return Err(EffectProductError("trailing mask template bytes".into()));
    }
    Ok(mask)
}

/// Canonical v1 bytes use the shared UI enums' declaration order and finite f32 bits.
/// Source locations, source function numbering and instance values are excluded.
pub fn encode_definition(program: &EffectProgram) -> Result<Vec<u8>, EffectProductError> {
    let payload = postcard::to_allocvec(&(
        program.parameters(),
        program.textures(),
        program.nodes(),
        program.output(),
    ))
    .map_err(|e| EffectProductError(e.to_string()))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(MAGIC.len() + payload.len())
        .map_err(|e| EffectProductError(e.to_string()))?;
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

#[derive(Deserialize)]
struct Parameter<'a> {
    #[serde(borrow)]
    name: &'a str,
    ty: Ty,
    default: Option<Constant>,
}

struct VectorSeed<'a, T> {
    count: usize,
    storage: &'a mut usize,
    marker: PhantomData<T>,
}
impl<'de, T: Deserialize<'de>> DeserializeSeed<'de> for VectorSeed<'_, T> {
    type Value = Vec<T>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct Values<'a, T>(VectorSeed<'a, T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Values<'_, T> {
            type Value = Vec<T>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a bounded effect table")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let count = seq
                    .size_hint()
                    .ok_or_else(|| de::Error::custom("effect table needs a declared length"))?;
                if count > self.0.count {
                    return Err(de::Error::custom(
                        "effect table count exceeds input or host limit",
                    ));
                }
                let bytes = count
                    .checked_mul(size_of::<T>())
                    .ok_or_else(|| de::Error::custom("effect storage overflow"))?;
                *self.0.storage = self
                    .0
                    .storage
                    .checked_sub(bytes)
                    .ok_or_else(|| de::Error::custom("effect storage budget exceeded"))?;
                let mut values = Vec::new();
                values.try_reserve_exact(count).map_err(de::Error::custom)?;
                while let Some(value) = seq.next_element()? {
                    if values.len() == count {
                        return Err(de::Error::custom("effect table length mismatch"));
                    }
                    values.push(value);
                }
                Ok(values)
            }
        }
        deserializer.deserialize_seq(Values(self))
    }
}

struct DefinitionSeed {
    limits: EffectLoadLimits,
    input_len: usize,
}
impl<'de> DeserializeSeed<'de> for DefinitionSeed {
    type Value = Arc<EffectProgram>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_tuple(4, self)
    }
}
impl<'de> Visitor<'de> for DefinitionSeed {
    type Value = Arc<EffectProgram>;
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a v1 effect definition")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut storage = self.limits.storage_bytes;
        let parameters: Vec<Parameter<'de>> = seq
            .next_element_seed(VectorSeed {
                count: self.limits.parameters.min(self.input_len),
                storage: &mut storage,
                marker: PhantomData,
            })?
            .ok_or_else(|| de::Error::custom("missing effect parameters"))?;
        #[derive(Deserialize)]
        struct Texture<'a> {
            #[serde(borrow)]
            name: &'a str,
        }
        let textures: Vec<Texture<'de>> = seq
            .next_element_seed(VectorSeed {
                count: self
                    .limits
                    .parameters
                    .saturating_sub(parameters.len())
                    .min(self.input_len),
                storage: &mut storage,
                marker: PhantomData,
            })?
            .ok_or_else(|| de::Error::custom("missing effect textures"))?;
        let texture_bytes = textures
            .iter()
            .try_fold(
                textures.len() * size_of::<EffectTextureParameter>(),
                |sum, texture| sum.checked_add(texture.name.len() + 2 * size_of::<usize>()),
            )
            .ok_or_else(|| de::Error::custom("effect texture storage overflow"))?;
        storage = storage
            .checked_sub(texture_bytes)
            .ok_or_else(|| de::Error::custom("effect texture storage budget exceeded"))?;
        let textures = textures
            .into_iter()
            .map(|texture| EffectTextureParameter {
                name: texture.name.into(),
            })
            .collect();
        let nodes: Vec<EffectNode> = seq
            .next_element_seed(VectorSeed {
                count: self.limits.nodes.min(self.input_len),
                storage: &mut storage,
                marker: PhantomData,
            })?
            .ok_or_else(|| de::Error::custom("missing effect nodes"))?;
        let output: Id = seq
            .next_element()?
            .ok_or_else(|| de::Error::custom("missing effect output"))?;
        let mut owned = Vec::new();
        let bytes = parameters
            .len()
            .checked_mul(size_of::<EffectParameter>())
            .ok_or_else(|| de::Error::custom("effect storage overflow"))?;
        storage = storage
            .checked_sub(bytes)
            .ok_or_else(|| de::Error::custom("effect storage budget exceeded"))?;
        for parameter in &parameters {
            storage = storage
                .checked_sub(parameter.name.len() + 2 * size_of::<usize>())
                .ok_or_else(|| de::Error::custom("effect name storage budget exceeded"))?;
        }
        owned
            .try_reserve_exact(parameters.len())
            .map_err(de::Error::custom)?;
        owned.extend(parameters.into_iter().map(|p| EffectParameter {
            name: p.name.into(),
            ty: p.ty,
            default: p.default,
        }));
        EffectProgram::with_textures(owned, textures, nodes, output).map_err(de::Error::custom)
    }
}

/// Decode shared typed IR only after length admission; reject trailing data.
pub fn decode_definition(
    bytes: &[u8],
    limits: EffectLoadLimits,
) -> Result<Arc<EffectProgram>, EffectProductError> {
    if bytes.len() > limits.bytes {
        return Err(EffectProductError(
            "effect definition byte budget exceeded".into(),
        ));
    }
    let payload = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| EffectProductError("invalid effect definition version".into()))?;
    let mut deserializer = postcard::Deserializer::from_bytes(payload);
    let program = DefinitionSeed {
        limits,
        input_len: payload.len(),
    }
    .deserialize(&mut deserializer)
    .map_err(|e| EffectProductError(e.to_string()))?;
    if !deserializer
        .finalize()
        .map_err(|e| EffectProductError(e.to_string()))?
        .is_empty()
    {
        return Err(EffectProductError(
            "trailing effect definition bytes".into(),
        ));
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_ui::stage::effect::{EffectOp as Op, EffectUnary as Unary};

    fn definition() -> Arc<EffectProgram> {
        EffectProgram::new(
            vec![EffectParameter {
                name: "progress".into(),
                ty: Ty::Float,
                default: Some(Constant::Float(0.25_f32.to_bits())),
            }],
            vec![EffectNode {
                ty: Ty::Float,
                op: Op::Parameter(0),
            }],
            Id(0),
        )
        .unwrap()
    }

    #[test]
    fn canonical_definition_roundtrip_and_bounded_tables() {
        let program = definition();
        let bytes = encode_definition(&program).unwrap();
        assert_eq!(
            decode_definition(&bytes, Default::default()).unwrap(),
            program
        );
        assert_eq!(
            encode_definition(&decode_definition(&bytes, Default::default()).unwrap()).unwrap(),
            bytes
        );
        for limits in [
            EffectLoadLimits {
                bytes: bytes.len() - 1,
                ..Default::default()
            },
            EffectLoadLimits {
                storage_bytes: 0,
                ..Default::default()
            },
            EffectLoadLimits {
                parameters: 0,
                ..Default::default()
            },
            EffectLoadLimits {
                nodes: 0,
                ..Default::default()
            },
        ] {
            assert!(decode_definition(&bytes, limits).is_err());
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode_definition(&trailing, Default::default()).is_err());
        let mut forged = MAGIC.to_vec();
        forged.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x0f]);
        assert!(decode_definition(&forged, Default::default()).is_err());
    }

    #[test]
    fn typed_graph_validation_runs_after_wire_decoding() {
        let parameters: Vec<EffectParameter> = Vec::new();
        for node in [
            EffectNode {
                ty: Ty::Float,
                op: Op::Constant(Constant::Float(f32::NAN.to_bits())),
            },
            EffectNode {
                ty: Ty::Float,
                op: Op::Unary {
                    op: Unary::Abs,
                    value: Id(0),
                },
            },
        ] {
            let mut bytes = MAGIC.to_vec();
            bytes.extend(
                postcard::to_allocvec(&(
                    parameters.clone(),
                    Vec::<EffectTextureParameter>::new(),
                    vec![node],
                    Id(0),
                ))
                .unwrap(),
            );
            assert!(decode_definition(&bytes, Default::default()).is_err());
        }
    }
}
