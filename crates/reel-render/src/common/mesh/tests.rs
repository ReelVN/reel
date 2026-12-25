use super::*;

#[test]
fn warped_image_moves_shared_vertices_without_moving_cropped_atlas_uvs() {
    use reel_ui::{
        frame::{FrameImage, FrameMesh, ImageWarp, WarpOffsets},
        imaging::Composite,
        peniko::{ImageBrush, ImageSampler},
        resources::ResourceHandle,
    };

    let at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    let admit = WarpOffsets::new;
    let mut offsets = vec![[0.; 2]; 6];
    offsets[1] = [-0.25, -0.5];
    let draw = FrameMesh {
        transform: Affine::translate((5., 6.)),
        bounds: Rect::new(10., 20., 90., 60.),
        brush: ImageBrush {
            image: FrameImage {
                resource: ResourceHandle {
                    registry: 1,
                    slot: 0,
                    generation: 1,
                },
                color: [0.5, 0.25, 0.125, 1.],
                appearance: None,
                source_rect: Some(Rect::new(4., 6., 44., 26.)),
            },
            sampler: ImageSampler {
                alpha: 0.5,
                ..Default::default()
            },
        },
        brush_transform: Affine::translate((-1., -4.)) * Affine::scale(0.5),
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        warp: ImageWarp {
            columns: 2,
            rows: 1,
            offsets: admit(offsets),
            weight: -0.5,
        },
    };
    let origin = [8. / 128., 16. / 64.];
    let layout = reel_core::texture::TextureLayout {
        logical_size: [48, 32],
        content_size: [48, 32],
        storage_size: [128, 64],
    };
    let sampling = ImageSampling::for_image(
        draw.brush.image.source_rect,
        layout,
        origin,
        [false; 2],
        true,
    );
    let texture_uv =
        Affine::translate((origin[0], origin[1])) * Affine::scale_non_uniform(1. / 128., 1. / 64.);
    let mesh = Mesh::warped_image(
        &draw,
        Affine::scale(2.),
        [260, 144],
        texture_uv,
        sampling,
        at,
    )
    .unwrap();
    assert_eq!(mesh.vertices.len(), 6);
    assert_eq!(mesh.indices, [0, 1, 4, 0, 4, 3, 1, 2, 5, 1, 5, 4]);
    // The top middle vertex moved from (50, 20) to (60, 30) before stage transforms.
    assert_eq!(mesh.vertices[1].position, [0., 0.]);
    assert_eq!(mesh.vertices[1].uv, [32. / 128., 22. / 64.]);
    assert_eq!(mesh.vertices[5].uv, [52. / 128., 42. / 64.]);
    for vertex in &mesh.vertices {
        assert_eq!(vertex.color, [0.125, 0.0625, 0.03125, 0.25]);
        assert_eq!(
            vertex.source_window,
            [12. / 128., 22. / 64., 40. / 128., 20. / 64.]
        );
    }
    drop(mesh);

    // Six horizontal strips, two fully visible, two crossing the viewport
    // edges and one at each end entirely outside. Removing strips must keep
    // the original UV interpolation, including when an endpoint folds back in.
    let mut draw = draw;
    draw.transform = Affine::translate((0., -30.));
    draw.warp.rows = 6;
    draw.warp.offsets = admit(vec![[0.; 2]; 21]);
    let project = |draw: &FrameMesh| {
        Mesh::warped_image(draw, Affine::IDENTITY, [100, 20], texture_uv, sampling, at)
    };
    let mesh = project(&draw).unwrap();
    assert_eq!(mesh.vertices.len(), 15);
    assert_eq!(mesh.indices.len(), 48);
    assert_eq!(mesh.vertices[6].uv, [12. / 128., 32. / 64.]);
    assert_eq!(mesh.vertices[6].position[1], 0.);
    let clipped = |draw: &FrameMesh| project(draw).unwrap();
    let mut reflected = draw.clone();
    reflected.transform = Affine::new([1., 0., 0., -1., 0., 50.]);
    let flipped = clipped(&reflected);
    assert_eq!(flipped.indices, mesh.indices);
    for (actual, original) in flipped.vertices.iter().zip(&mesh.vertices) {
        assert_eq!(actual.uv, original.uv);
        assert_eq!(actual.position[1], -original.position[1]);
    }
    drop(flipped);
    drop(mesh);
    // Shear moves only the right end of the second line into the one-pixel
    // guard. Both vertices of the first band must survive in that column.
    let mut sheared = draw.clone();
    sheared.transform = Affine::new([1., 0.25, 0., 1., 0., -50.]);
    assert_eq!(clipped(&sheared).vertices.len(), 21);
    let mut folded = draw.warp.offsets.to_vec();
    folded[19][1] = 1.;
    draw.warp.offsets = admit(folded);
    assert_eq!(clipped(&draw).vertices.len(), 18);
    draw.transform = Affine::translate((0., 50.));
    let hidden = project(&draw).unwrap();
    assert!(hidden.indices.is_empty());
    assert_eq!(hidden.vertices.capacity(), 0);
    // A discarded row may still have an invalid source transform.
    draw.brush_transform = Affine::scale_non_uniform(1., f64::from(f32::MAX) * 64. / 58.);
    assert!(matches!(project(&draw), Err(GpuError::Unsupported { .. })));
}

use reel_ui::core::Widget;
#[test]
fn rectangle_clip_preserves_triangle_area_and_affine_attributes() {
    let mut mesh = Mesh::new();
    mesh.quad(Rect::new(-2., -2., 2., 2.), Rect::new(0., 0., 1., 1.))
        .unwrap();
    for vertex in &mut mesh.vertices {
        vertex.color = [vertex.uv[0], vertex.uv[1], 0.25, 0.5];
        vertex.source_window = [0.1, 0.2, -0.5, 0.75];
    }
    let clip = RectClip {
        bounds: [-0.5, -0.25, 1., 0.75],
    };
    let output = mesh.clipped(clip).unwrap().unwrap();
    let mut area = 0.;
    for triangle in output.indices.as_chunks::<3>().0 {
        let p: [[f32; 2]; 3] =
            std::array::from_fn(|i| output.vertices[triangle[i] as usize].position);
        area += ((p[1][0] - p[0][0]) * (p[2][1] - p[0][1])
            - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]))
            .abs()
            * 0.5;
    }
    assert!((area - 1.5).abs() < 1e-6);
    for vertex in &output.vertices {
        assert!(clip.contains(vertex));
        for axis in 0..2 {
            let expected = (vertex.position[axis] + 2.) / 4.;
            assert!((vertex.uv[axis] - expected).abs() < 1e-6);
            assert!((vertex.color[axis] - expected).abs() < 1e-6);
        }
        assert_eq!(vertex.color[2..], [0.25, 0.5]);
        assert_eq!(vertex.source_window, [0.1, 0.2, -0.5, 0.75]);
    }
    assert!(output.clipped(clip).unwrap().is_none());
    // Both original triangles cross their shared diagonal. Its intersection
    // must carry identical attributes in both clipped output polygons.
    for point in [[-0.25, -0.25], [0.75, 0.75]] {
        let shared: Vec<_> = output
            .vertices
            .iter()
            .filter(|vertex| vertex.position == point)
            .collect();
        assert_eq!(shared.len(), 2);
        assert_eq!(bytemuck::bytes_of(shared[0]), bytemuck::bytes_of(shared[1]));
    }
    assert!(
        mesh.clipped(RectClip {
            bounds: [3., 3., 4., 4.]
        },)
            .unwrap()
            .unwrap()
            .indices
            .is_empty()
    );
    assert_eq!(mesh.vertices.len(), 4);
    drop(output);
    drop(mesh);
}

#[test]
fn stroke_float32_boundary_has_no_assertion_or_silent_clamp() {
    let at = RecordLocation {
        fragment: 7,
        command: 3,
        mask_depth: 2,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    for join in [
        reel_ui::kurbo::Join::Miter,
        reel_ui::kurbo::Join::Bevel,
        reel_ui::kurbo::Join::Round,
    ] {
        for miter in [0., 0.5, 1. - f64::EPSILON, 1., 1e300] {
            let stroke = Stroke::new(5.).with_join(join).with_miter_limit(miter);
            let result = std::panic::catch_unwind(|| stroke_options(&stroke, at));
            let result = result.expect("GPU boundary must never panic");
            if join == reel_ui::kurbo::Join::Miter && miter == 1e300 {
                assert!(
                    matches!(result, Err(GpuError::Unsupported { at: location, .. }) if location == at)
                );
            } else {
                let options = result.unwrap();
                assert_eq!(options.miter_limit, 1.);
                if join == reel_ui::kurbo::Join::Miter && miter < 1. {
                    assert_eq!(options.line_join, lyon_tessellation::LineJoin::Bevel);
                }
            }
        }
    }
    for width in [-1., -f64::MIN_POSITIVE, f64::MIN_POSITIVE, 1e300, f64::NAN] {
        assert!(
            matches!(stroke_options(&Stroke::new(width), at), Err(GpuError::Unsupported { at: location, .. }) if location == at)
        );
    }
    assert!(stroke_options(&Stroke::new(0.), at).is_ok());
}
