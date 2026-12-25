//! Paint shaders are created when first used.
use super::{GpuError, NAMES, Shader, create_program_with_vertex, native};
use std::cell::OnceCell;

use crate::common::mesh::DirectPaint;

macro_rules! paint_kinds {
    ($($kind:ident => $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug)]
        pub(crate) enum Kind { $($kind),* }
        const COUNT: usize = [$(stringify!($kind)),*].len();
        impl Kind {
            #[cfg(feature="profiling")]
            pub(crate) fn diagnostic_label(self)->&'static str {
                match self { $(Self::$kind => $name),* }
            }
            fn code(self,clipped:bool)->native::ShaderCode<'static>{
                match self {
                    $(Self::$kind=>if clipped {shader_code!($name)} else {
                        native::ShaderCode::GxpBinary(include_bytes!(concat!(env!("OUT_DIR"),"/",$name,"_unclipped.gxp")))
                    }),*
                }
            }
        }
    }
}
paint_kinds! {
    Direct=>"paint_direct",
    Regional=>"paint_regional",
    Solid=>"paint_solid",
    DirectCoverage=>"paint_direct_coverage",
    DirectBounded=>"paint_direct_bounded",
    RegionalBounded=>"paint_regional_bounded",
    SolidBounded=>"paint_solid_bounded",
    Rgba=>"paint_rgba",
    Coverage=>"paint_coverage",
    Gradient=>"paint_gradient",
    GlyphGradient=>"paint_glyph_gradient",
    Appearance=>"paint_appearance",
    Packed=>"paint_packed",
    Video=>"paint_video",
    VideoAppearance=>"paint_video_appearance",
    VideoDirectNv12=>"paint_video_direct_nv12",
}
impl Kind {
    pub(crate) fn direct(kind: DirectPaint, bounded: bool) -> Self {
        match (kind, bounded) {
            (DirectPaint::Rgba, false) => Self::Direct,
            (DirectPaint::Rgba, true) => Self::DirectBounded,
            (DirectPaint::RegionalRgba, false) => Self::Regional,
            (DirectPaint::RegionalRgba, true) => Self::RegionalBounded,
            (DirectPaint::Solid, false) => Self::Solid,
            (DirectPaint::Solid, true) => Self::SolidBounded,
            (DirectPaint::Coverage, _) => Self::DirectCoverage,
        }
    }
    pub(crate) fn unclamped(self) -> Option<Self> {
        match self {
            Self::Regional => Some(Self::Direct),
            Self::RegionalBounded => Some(Self::DirectBounded),
            _ => None,
        }
    }
}
pub(crate) struct PaintPrograms {
    entries: [OnceCell<Box<Shader>>; COUNT * 4],
}
impl PaintPrograms {
    pub fn new() -> Self {
        Self {
            entries: std::array::from_fn(|_| OnceCell::new()),
        }
    }
    pub fn get(
        &self,
        device: &super::super::ownership::Device,
        kind: Kind,
        clipped: bool,
        instanced: bool,
    ) -> Result<&Shader, GpuError> {
        let slot =
            &self.entries[kind as usize * 4 + usize::from(clipped) * 2 + usize::from(instanced)];
        if slot.get().is_none() {
            #[cfg(feature = "profiling")]
            eprintln!(
                "[reel-render] paint shader={kind:?} clipped={clipped} instanced={instanced}"
            );
            let bounded = matches!(
                kind,
                Kind::DirectBounded | Kind::RegionalBounded | Kind::SolidBounded
            );
            let vertex = match (instanced, bounded) {
                (false, false) => shader_code!("vertex"),
                (false, true) => shader_code!("vertex_bounded"),
                (true, false) => shader_code!("vertex_instances"),
                (true, true) => shader_code!("vertex_instances_bounded"),
            };
            let program =
                create_program_with_vertex(device, vertex, kind.code(clipped), clipped, instanced)?;
            let uniforms = std::array::from_fn(|index| program.uniform(NAMES[index]));
            let entry = Box::new(Shader { program, uniforms });
            assert!(slot.set(entry).is_ok(), "single-threaded program creation");
        }
        Ok(slot.get().unwrap())
    }
}
