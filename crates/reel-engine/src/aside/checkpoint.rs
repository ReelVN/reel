//! Code-independent checkpoint storage and coordination.

mod capture;
mod context;
mod flow;
mod interaction;
mod load;
mod record;
mod restore;
pub use capture::{CapturedCheckpoint, CheckpointCapture, CheckpointError};
#[cfg(test)]
pub(in crate::aside) use flow::FlowPreparation;
pub(in crate::aside) use flow::{FlowRuntime, flow_continuation};
pub(in crate::aside) use flow::{contract, describe, documentation};
pub(in crate::aside) use interaction::ChoiceKeys;
pub use load::CheckpointLoad;
pub use record::{CheckpointBinding, CheckpointRecord};
use restore::{CheckpointDataRestore, CheckpointResumeCursor, FramePlan, RestoredCheckpoint};
