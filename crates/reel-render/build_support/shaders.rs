//! Native Cg builtin shader variants compiled offline to GXP.

pub struct Shader {
    pub name: String,
    pub vertex: bool,
    pub source: String,
}

pub fn sources() -> Vec<Shader> {
    sources_at(std::path::Path::new("."))
}

pub fn sources_at(root: &std::path::Path) -> Vec<Shader> {
    let mut shaders = Vec::new();
    let read = |name: &str| {
        let path = root.join(format!("src/gxm/shaders/{name}.cg"));
        println!("cargo:rerun-if-changed={}", path.display());
        std::fs::read_to_string(path).expect("read shader source")
    };
    let mut add = |name: &str, vertex, source: &str, defines: &str| {
        let source = format!("{defines}\n{source}");
        shaders.push(Shader {
            name: name.into(),
            vertex,
            source,
        });
    };
    for name in [
        "vertex",
        "vertex_instances",
        "composite_vertex",
        "effect_vertex",
        "effect_padded_vertex",
    ] {
        add(name, true, &read(name), "");
    }
    add("effect_resample", false, &read("effect_resample"), "");
    let composite = read("composite");
    for (name, define) in [
        ("composite", ""),
        ("source_over", "REEL_SOURCE_OVER_ONLY"),
        ("alpha_mask", "REEL_ALPHA_MASK_ONLY"),
        ("extended_blend", "REEL_EXTENDED_BLEND"),
        ("transition", "REEL_TRANSITION_ONLY"),
        ("masked_transition", "REEL_MASKED_TRANSITION_ONLY"),
    ] {
        add(
            name,
            false,
            &composite,
            &if define.is_empty() {
                String::new()
            } else {
                format!("#define {define}")
            },
        );
    }
    let mask = read("mask");
    for capacity in [8, 16, 32] {
        let nodes = format!("#define REEL_MASK_NODES {capacity}");
        add(&format!("mask_{capacity}"), false, &mask, &nodes);
        add(
            &format!("mask_{capacity}_composite"),
            false,
            &mask,
            &format!("{nodes}\n#define REEL_MASK_COMPOSITE"),
        );
    }
    add(
        "vertex_bounded",
        true,
        &read("vertex"),
        "#define REEL_BOUNDED",
    );
    add(
        "vertex_instances_bounded",
        true,
        &read("vertex_instances"),
        "#define REEL_BOUNDED",
    );
    let paint = read("paint");
    for (name, alpha, regional) in [
        ("paint_direct", 0, false),
        ("paint_regional", 0, true),
        ("paint_direct_coverage", 1, false),
        ("paint_solid", 2, false),
    ] {
        let defines = format!(
            "#define REEL_DIRECT {alpha}\n{}",
            if regional {
                "#define REEL_REGIONAL"
            } else {
                ""
            }
        );
        if alpha != 1 {
            for clipped in [false, true] {
                add(
                    &format!("{name}_bounded{}", if clipped { "" } else { "_unclipped" }),
                    false,
                    &paint,
                    &format!(
                        "{defines}\n#define REEL_BOUNDED\n{}",
                        if clipped {
                            ""
                        } else {
                            "#define REEL_UNCLIPPED"
                        }
                    ),
                );
            }
        }
        add(name, false, &paint, &defines);
        add(
            &format!("{name}_unclipped"),
            false,
            &paint,
            &format!("{defines}\n#define REEL_UNCLIPPED"),
        );
    }
    for (name, kind, style) in [
        ("paint_rgba", 0, 0),
        ("paint_coverage", 1, 0),
        ("paint_gradient", 0, 2),
        ("paint_glyph_gradient", 1, 2),
        ("paint_appearance", 0, 1),
        ("paint_packed", 3, 1),
        ("paint_video", 2, 0),
        ("paint_video_appearance", 2, 1),
    ] {
        let defines = format!("#define REEL_SOURCE_KIND {kind}\n#define REEL_STYLE {style}");
        add(name, false, &paint, &defines);
        add(
            &format!("{name}_unclipped"),
            false,
            &paint,
            &format!("{defines}\n#define REEL_UNCLIPPED"),
        );
    }
    for clipped in [false, true] {
        add(
            &format!(
                "paint_video_direct_nv12{}",
                if clipped { "" } else { "_unclipped" }
            ),
            false,
            &paint,
            &format!(
                "#define REEL_NV12_DIRECT\n{}",
                if clipped {
                    ""
                } else {
                    "#define REEL_UNCLIPPED"
                }
            ),
        );
    }
    add("present", false, &read("present"), "");
    add("clear_vertex", true, &read("clear_vertex"), "");
    add("clear", false, &read("clear"), "");
    shaders
}
