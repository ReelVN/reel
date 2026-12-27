//! Paint shaders are created when first used.
use super::{GpuError, NAMES, Shader, create_program_with_vertex, native};
use std::cell::OnceCell;

macro_rules! paint_kinds {
    ($($kind:ident => $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug,PartialEq,Eq)]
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
    Solid=>"paint_solid",
    Rgba=>"paint_rgba",
    Region=>"paint_region",
    Coverage=>"paint_coverage",
    Gradient=>"paint_gradient",
    GlyphGradient=>"paint_glyph_gradient",
    Appearance=>"paint_appearance",
    Packed=>"paint_packed",
    Video=>"paint_video",
    VideoAppearance=>"paint_video_appearance",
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
            let vertex = if instanced {
                shader_code!("vertex_instances")
            } else {
                shader_code!("vertex")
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
