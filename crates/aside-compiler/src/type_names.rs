//! Projection of the VM's source names onto the compiler's structural type hints.
use crate::semantic::TypeHint;
use aside_vm::bytecode::BuiltinType as B;

#[cfg(feature = "frontend")]
/// Built-in annotation names accepted by the compiler and offered by the editor.
pub const BUILTIN_TYPE_NAMES: &[&str] = B::NAMES;

macro_rules! structural_hints {
    ($($name:ident => $variant:ident),+ $(,)?) => {
        $(pub(crate) const $name: &str = B::$variant.name();)+
        impl From<B> for TypeHint {
            fn from(ty: B) -> Self {
                match ty {
                    $(B::$variant => Self::$variant,)+
                    other => Self::Named(other.name().into()),
                }
            }
        }
        #[cfg(feature = "frontend")]
        impl TypeHint {
            pub(crate) fn builtin(name: &str) -> Option<Self> {
                B::from_name(name).map(Self::from)
            }
            pub(crate) fn as_builtin(&self) -> Option<B> {
                match self {
                    $(Self::$variant => Some(B::$variant),)+
                    Self::Named(name) => B::from_name(name),
                    _ => None,
                }
            }
        }
    };
}
structural_hints! {
    ANY => Any, CLOSURE => Closure, NULL => Null, BOOL => Bool, INT => Int, FLOAT => Float,
    STRING => String, ARRAY => Array, DICT => Dict, FUTURE => Future, GENERATOR => Generator,
}
#[cfg(feature = "frontend")]
pub(crate) const BYTES: &str = B::Bytes.name();
#[cfg(feature = "frontend")]
pub(crate) const RANGE: &str = B::Range.name();
#[cfg(feature = "frontend")]
pub(crate) const TUPLE: &str = B::Tuple.name();
#[cfg(feature = "frontend")]
pub(crate) const BINDING: &str = B::PropertyRef.name();
