//! Shared source spellings for HIR diagnostics, host signatures and analysis.
//! Host declarations also format types in builds without the source frontend.
macro_rules! builtin_types {
    ($($name:ident = $spelling:literal => $variant:ident,)+
     @named { $($alias:ident = $named:literal,)+ }) => {
        $(pub(crate) const $name: &str = $spelling;)+
        $(
            #[cfg(feature = "frontend")]
            pub(crate) const $alias: &str = $named;
        )+

        /// Built-in annotation names accepted by the compiler and offered by the editor.
        #[cfg(feature = "frontend")]
        pub const BUILTIN_TYPE_NAMES: &[&str] = &[$($name,)+ $($alias,)+];

        #[cfg(feature = "frontend")]
        impl crate::semantic::TypeHint {
            pub(crate) fn builtin(name: &str) -> Option<Self> {
                Some(match name {
                    $($name => Self::$variant,)+
                    $($alias)|+ => Self::Named(name.into()),
                    _ => return None,
                })
            }
        }
    };
}

builtin_types! {
    ANY = "any" => Any,
    CLOSURE = "closure" => Closure,
    NULL = "null" => Null,
    BOOL = "bool" => Bool,
    INT = "int" => Int,
    FLOAT = "float" => Float,
    STRING = "string" => String,
    ARRAY = "array" => Array,
    DICT = "dict" => Dict,
    FUTURE = "Future" => Future,
    GENERATOR = "generator" => Generator,
    @named {
        BYTES = "Bytes",
        TEXT_BUFFER = "TextBuffer",
        BYTE_BUFFER = "ByteBuffer",
        SET = "Set",
        RANGE = "Range",
        ITERATOR = "Iterator",
        ASYNC_ITERATOR = "AsyncIterator",
        THREAD = "thread",
        WEAK_REF = "weakref",
        CLASS = "class",
        INSTANCE = "instance",
        BINDING = "Binding",
        TUPLE = "tuple",
    }
}
