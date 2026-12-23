//! Faults and error conversion at the Aside host boundary.
use super::{FaultKind, HeapError, SessionError, VmError, source};

#[derive(Debug)]
pub enum AdapterError {
    /// The supplied story's initializer or game entry is invalid.
    StoryEntry(source::InvalidStoryEntry),
    Declaration(aside_host::DeclarationError),
    Vm(VmError),
    Heap(HeapError),
    Session(SessionError),
    Input(&'static str),
    Asset(String),
    InputQueue(reel_core::result::RejectReason),
    Markup(reel_core::text::MarkupError),
    Allocation,
    Stage(reel_ui::stage::StageError),
    State(aside_vm::typed_data::SchemaError),
    Resume(aside_vm::resume::ResumeError),
}
impl From<source::InvalidStoryEntry> for AdapterError {
    fn from(error: source::InvalidStoryEntry) -> Self {
        Self::StoryEntry(error)
    }
}
impl From<aside_vm::resume::ResumeError> for AdapterError {
    fn from(error: aside_vm::resume::ResumeError) -> Self {
        Self::Resume(error)
    }
}
impl From<aside_vm::typed_data::SchemaError> for AdapterError {
    fn from(error: aside_vm::typed_data::SchemaError) -> Self {
        match error {
            aside_vm::typed_data::SchemaError::Heap(error) => Self::Heap(error),
            aside_vm::typed_data::SchemaError::Allocation => Self::Allocation,
            error => Self::State(error),
        }
    }
}
impl From<reel_ui::stage::StageError> for AdapterError {
    fn from(error: reel_ui::stage::StageError) -> Self {
        Self::Stage(error)
    }
}
impl From<VmError> for AdapterError {
    fn from(e: VmError) -> Self {
        Self::Vm(e)
    }
}
impl From<HeapError> for AdapterError {
    fn from(e: HeapError) -> Self {
        Self::Heap(e)
    }
}
impl From<aside_host::DeclarationError> for AdapterError {
    fn from(error: aside_host::DeclarationError) -> Self {
        Self::Declaration(error)
    }
}
impl From<aside_host::Error> for AdapterError {
    fn from(error: aside_host::Error) -> Self {
        match error {
            aside_host::Error::Heap(error) => Self::Heap(error),
            aside_host::Error::Vm(error) => Self::Vm(error),
            aside_host::Error::Allocation => Self::Allocation,
            aside_host::Error::Arguments => {
                Self::Input("native argument count differs from declaration")
            }
        }
    }
}
impl From<SessionError> for AdapterError {
    fn from(e: SessionError) -> Self {
        Self::Session(e)
    }
}
impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StoryEntry(error) => write!(f, "{error}"),
            Self::Input(message) => f.write_str(message),
            Self::Heap(HeapError::PropertyInput(message))
            | Self::Vm(VmError::Heap(HeapError::PropertyInput(message))) => f.write_str(message),
            Self::Heap(error) => write!(f, "{error}"),
            Self::Vm(error) => write!(f, "{error}"),
            Self::Declaration(error) => write!(f, "{error}"),
            Self::Asset(message) => f.write_str(message),
            Self::State(error) => write!(f, "{error}"),
            Self::Resume(error) => write!(f, "{error}"),
            _ => write!(f, "{self:?}"),
        }
    }
}
impl std::error::Error for AdapterError {}
impl AdapterError {
    /// Language failures at the pending native's source location. Identity or
    /// internal ownership failures remain host errors and are not disguised.
    pub fn native_fault_kind(&self) -> Option<FaultKind> {
        match self {
            Self::Vm(VmError::Effect) => Some(FaultKind::Effect),
            Self::Vm(VmError::Limit) => Some(FaultKind::Resource),
            Self::InputQueue(_) => Some(FaultKind::Resource),
            Self::Input(_) | Self::Declaration(_) | Self::Markup(_) | Self::State(_) => {
                Some(FaultKind::Type)
            }
            Self::Stage(_) => Some(FaultKind::Type),
            Self::Allocation | Self::Session(SessionError::AllocationFailed) => {
                Some(FaultKind::Resource)
            }
            Self::Session(
                SessionError::EmptyChoiceKey
                | SessionError::EmptyChoices
                | SessionError::DuplicateChoiceKey
                | SessionError::SingleDialogueLineRequired
                | SessionError::InvalidTextComposition,
            ) => Some(FaultKind::Type),
            Self::Session(SessionError::InvalidDialogueHandle) => Some(FaultKind::InvalidState),
            Self::Heap(error) | Self::Vm(VmError::Heap(error)) => match error {
                HeapError::ConcurrentModification => Some(FaultKind::ConcurrentModification),
                HeapError::WrongKind | HeapError::TypeMismatch | HeapError::PropertyInput(_) => {
                    Some(FaultKind::Type)
                }
                HeapError::RetiredHost | HeapError::BindingCycle => Some(FaultKind::InvalidState),
                HeapError::ReadOnly => Some(FaultKind::ReadOnly),
                HeapError::OutOfBounds => Some(FaultKind::OutOfBounds),
                HeapError::ObjectCapacity
                | HeapError::RootCapacity
                | HeapError::ResourceLimit { .. }
                | HeapError::OperationLimit { .. } => Some(FaultKind::Resource),
                _ => None,
            },
            _ => None,
        }
    }
}
