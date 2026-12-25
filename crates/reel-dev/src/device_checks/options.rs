//! Select a native device rendering check.
use clap::{Parser, ValueEnum};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(super) enum Check {
    All,
    Render,
    ClearSwap,
    Fence,
    Empty,
    Solid,
    Rgba,
    RegionalInstances,
    Text,
    TextPlain,
    TextStyled,
    Offscreen,
    MaskChain,
    MaskThreshold,
    MaskDag,
    MaskStatic,
    Resources,
    VideoColor,
    BlendColor,
    CompositeColor,
    CompositeReference,
}

#[cfg(target_os = "vita")]
impl Check {
    pub(super) fn name(self) -> String {
        self.to_possible_value().unwrap().get_name().to_owned()
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "reel-device-checks",
    about = "Validate native rendering contracts"
)]
pub(super) struct Options {
    /// Run a bounded hardware contract check; all excludes stored-reference cases.
    #[arg(long, value_enum, default_value = "all")]
    pub(super) case: Check,
}
