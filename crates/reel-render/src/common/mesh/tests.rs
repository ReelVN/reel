use super::*;

#[test]
fn warped_image_moves_shared_vertices_without_moving_cropped_atlas_uvs() {
    use reel_ui::{
        frame::{FrameImage, FrameMesh, ImageWarp, WarpOffsets},
        imaging::Composite,
        peniko::{ImageBrush, ImageSampler},
        resources::ResourceHandle,
    };
    let limits = super::super::GpuLimits::default();
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let allocation = || Allocation::new(&shared, &local, limits.transient_bytes, 1 << 20);
    let at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    let admit = |points: Vec<[f32; 2]>| {
        let ticket = shared
            .resources
            .reserve(WarpOffsets::bytes(points.capacity()))
            .unwrap();
        WarpOffsets::new(points, ticket)
    };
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
        allocation(),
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
    let project = |draw: &FrameMesh, allocation: Allocation| {
        Mesh::warped_image(
            allocation,
            draw,
            Affine::IDENTITY,
            [100, 20],
            texture_uv,
            sampling,
            at,
        )
    };
    // The storage limit fits the retained five lines but not the original seven.
    let clipped_bytes = (15 * size_of::<Vertex>() + 48 * size_of::<u32>()) as u64;
    let constrained = Budgets::new(super::super::GpuLimits {
        transient_bytes: clipped_bytes,
        ..limits
    });
    let tight = Allocation::new(&shared, &constrained, clipped_bytes, 1 << 20);
    let mesh = project(&draw, tight).unwrap();
    assert_eq!(constrained.transient.usage().bytes, clipped_bytes);
    assert_eq!(mesh.vertices.len(), 15);
    assert_eq!(mesh.indices.len(), 48);
    assert_eq!(mesh.vertices[6].uv, [12. / 128., 32. / 64.]);
    assert_eq!(mesh.vertices[6].position[1], 0.);
    let clipped = |draw: &FrameMesh| project(draw, allocation()).unwrap();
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
    assert_eq!(constrained.transient.usage().bytes, 0);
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
    let hidden = project(&draw, Allocation::new(&shared, &local, 0, 0)).unwrap();
    assert!(hidden.indices.is_empty());
    assert_eq!(hidden.vertices.capacity(), 0);
    // A discarded row may still have an invalid source transform.
    draw.brush_transform = Affine::scale_non_uniform(1., f64::from(f32::MAX) * 64. / 58.);
    assert!(matches!(
        project(&draw, allocation()),
        Err(GpuError::Unsupported { .. })
    ));
    assert_eq!(shared.transient.usage().bytes, 0);
    assert_eq!(local.transient.usage().bytes, 0);
}

#[test]
fn bounded_color_proof_follows_images_cache_clip_and_mixed_batches() {
    let limits = super::super::GpuLimits::default();
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let allocation = || Allocation::new(&shared, &local, limits.transient_bytes, 1 << 20);
    let at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    let mut mesh = Mesh::new(allocation());
    let bounded = |mesh: &Mesh| {
        mesh.bounded_color.paint(
            Some(DirectPaint::Rgba),
            Some(reel_core::texture::TextureFormat::Rgba8),
        )
    };
    for color in [[0.5; 4], [1.; 4], [1.1; 4]] {
        mesh.image_quad(
            Rect::new(0., 0., 10., 10.),
            Affine::IDENTITY,
            Affine::IDENTITY,
            [10; 2],
            ImagePaint {
                color,
                sampling: ImageSampling::new(None, [10; 2], [false; 2]),
            },
            at,
        )
        .unwrap();
        assert_eq!(bounded(&mesh), color[0] <= 1.);
        assert_eq!(bounded(&mesh.cache_copy()), bounded(&mesh));
    }
    transform(
        &mut mesh,
        Affine::IDENTITY,
        [10; 2],
        Affine::IDENTITY,
        [0.5; 4],
        at,
    )
    .unwrap();
    assert!(bounded(&mesh));
    let clipped = mesh
        .clipped(
            RectClip {
                bounds: [-0.95, -0.95, -0.85, -0.85],
            },
            allocation(),
        )
        .unwrap()
        .unwrap();
    assert!(bounded(&clipped));
    let mut other = Mesh::new(allocation());
    other
        .indexed_triangles(
            &[Vertex {
                color: [2.; 4],
                ..mesh.vertices[0]
            }; 3],
            0..3,
        )
        .unwrap();
    mesh.append(&other).unwrap();
    assert!(!bounded(&mesh));
}

#[test]
fn mesh_growth_charges_relocation_peak_and_rolls_back_both_ledgers() {
    let limits = super::super::GpuLimits {
        transient_bytes: 600,
        ..Default::default()
    };
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let mut mesh = Mesh::new(Allocation::new(&shared, &local, 600, 1 << 20));
    mesh.quad(Rect::new(0., 0., 4., 3.), Rect::ZERO).unwrap();
    let original = bytemuck::cast_slice::<_, u8>(&mesh.vertices).to_vec();
    let pointer = mesh.vertices.as_ptr();
    assert_eq!(shared.transient.usage().bytes, 216);
    assert_eq!(local.transient.usage().tickets, 1);

    // Other scratch in this preparation is a local admission failure.
    let local_pressure = local.transient.reserve(1).unwrap();
    assert!(matches!(
        mesh.quad(Rect::new(5., 0., 9., 3.), Rect::ZERO),
        Err(GpuError::Budget { requested: 384, .. })
    ));
    assert_eq!(shared.transient.usage().bytes, 216);
    assert_eq!(local.transient.usage().bytes, 217);
    assert_eq!(mesh.vertices.as_ptr(), pointer);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&mesh.vertices), original);
    drop(local_pressure);

    let pressure = shared.transient.reserve(1).unwrap();
    assert!(matches!(
        mesh.quad(Rect::new(5., 0., 9., 3.), Rect::ZERO),
        Err(GpuError::Pressure { requested: 384, .. })
    ));
    assert_eq!(shared.transient.usage().bytes, 217);
    assert_eq!(local.transient.usage().bytes, 216);
    assert_eq!(local.transient.usage().tickets, 1);
    assert_eq!(mesh.vertices.as_ptr(), pointer);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&mesh.vertices), original);
    drop(pressure);

    mesh.quad(Rect::new(5., 0., 9., 3.), Rect::ZERO).unwrap();
    for usage in [shared.transient.usage(), local.transient.usage()] {
        assert_eq!(usage.bytes, 432);
        assert_eq!(usage.peak_bytes, 600, "216 old + 384 replacement vertices");
        assert_eq!(usage.tickets, 1);
    }
    drop(mesh);
    assert_eq!(shared.transient.usage().bytes, 0);
    assert_eq!(local.transient.usage().bytes, 0);
}

#[test]
fn rectangle_fill_matches_path_mesh_through_transforms_and_clipping() {
    let limits = super::super::GpuLimits::default();
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let allocation = || Allocation::new(&shared, &local, limits.transient_bytes, 1 << 20);
    let at = RecordLocation {
        fragment: 2,
        command: 7,
        mask_depth: 0,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    let equal = |a: &Mesh, b: &Mesh| {
        assert_eq!(a.indices, b.indices);
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&a.vertices),
            bytemuck::cast_slice::<_, u8>(&b.vertices),
        );
    };
    for rect in [
        Rect::new(0., 0., 30., 20.),
        Rect::new(30., 0., 0., 20.),
        Rect::new(0., 20., 30., 0.),
        Rect::new(30., 20., 0., 0.),
        Rect::new(-0., -0., 30.25, 20.5),
        Rect::new(-11.25, -5.5, 2.125, 7.75),
        Rect::new(2., 3., 2., 20.),
        Rect::new(2., 3., 30., 3.),
        Rect::new(2., 3., 2., 3.),
        Rect::new(1., 2., 1.0000000001, 3.),
        Rect::new(0., 0., f64::from(f32::MIN_POSITIVE), 1.),
    ] {
        for fill in [Fill::NonZero, Fill::EvenOdd] {
            for outer in [
                Affine::IDENTITY,
                Affine::translate((13.5, 7.25)) * Affine::scale(0.6666667),
                Affine::translate((40., 30.)) * Affine::scale_non_uniform(-1.25, 0.75),
                Affine::translate((20., 10.)) * Affine::rotate(0.17),
                Affine::new([1., 0.3, -0.2, 1., 10., 20.]),
            ] {
                let mut direct =
                    tessellate(&Geometry::Rect(rect), fill, None, at, allocation()).unwrap();
                let mut path = tessellate(
                    &Geometry::Path(rect.to_path(0.1)),
                    fill,
                    None,
                    at,
                    allocation(),
                )
                .unwrap();
                equal(&direct, &path);
                let uv = Affine::scale_non_uniform(0.05, -0.03) * Affine::translate((-4., 6.));
                for mesh in [&mut direct, &mut path] {
                    transform(mesh, outer, [96, 64], uv, [0.2, 0.1, 0.3, 0.4], at).unwrap();
                }
                equal(&direct, &path);
                let clip = RectClip {
                    bounds: [-0.65, -0.25, 0.1, 0.8],
                };
                match (
                    direct.clipped(clip, allocation()).unwrap(),
                    path.clipped(clip, allocation()).unwrap(),
                ) {
                    (None, None) => (),
                    (Some(a), Some(b)) => equal(&a, &b),
                    _ => panic!("identical meshes must take the same clip path"),
                }
            }
        }
    }
    for x in [f64::NAN, f64::INFINITY, -f64::INFINITY, 1e100] {
        assert!(matches!(
            tessellate(
                &Geometry::Rect(Rect::new(x, 0., 1., 1.)),
                Fill::NonZero, None, at, allocation(),
            ),
            Err(GpuError::Unsupported { at: location, .. }) if location == at
        ));
    }
    assert_eq!(shared.transient.usage().bytes, 0);
    assert_eq!(local.transient.usage().bytes, 0);
}

#[test]
fn direct_paint_keeps_windows_repetition_styles_and_block_alpha_distinct() {
    use reel_core::texture::{TextureFormat, TextureLayout};
    let limits = super::super::GpuLimits::default();
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let mut mesh = Mesh::new(Allocation::new(
        &shared,
        &local,
        limits.transient_bytes,
        1 << 20,
    ));
    mesh.quad(Rect::new(0., 0., 4., 4.), Rect::new(-1., -1., 2., 2.))
        .unwrap();
    let solid = mesh.direct_paint(PaintSource::Solid, [false; 2], None, None);
    assert_eq!(solid, Some(DirectPaint::Solid));
    assert_eq!(mesh.opaque_paint(solid), Some(OpaquePaint::Solid));
    assert_eq!(mesh.direct_coverage(None), Some(DirectPaint::Coverage));
    for (format, expected) in [
        (None, DirectPaint::Rgba),
        (Some(TextureFormat::Bc1Rgb), DirectPaint::Bc1),
        (Some(TextureFormat::Bc3Rgba), DirectPaint::Bc3),
    ] {
        assert_eq!(
            mesh.direct_paint(PaintSource::Texture, [false; 2], None, format),
            Some(expected)
        );
        assert_eq!(
            mesh.opaque_paint(Some(expected)),
            (expected == DirectPaint::Bc1).then_some(OpaquePaint::Bc1)
        );
    }
    // A partially covered edge or authored alpha prevents replacement for
    // the whole draw, even when its first vertex and texture are opaque.
    for alpha in [0., 0.5, f32::NAN] {
        mesh.vertices[3].color[3] = alpha;
        assert_eq!(mesh.opaque_paint(Some(DirectPaint::Bc1)), None);
        assert_eq!(mesh.opaque_paint(solid), None);
    }
    mesh.vertices[3].color[3] = 1.;
    assert_eq!(mesh.opaque_paint(None), None);
    assert_eq!(
        mesh.direct_paint(PaintSource::Texture, [true, false], None, None),
        None
    );
    assert_eq!(
        mesh.direct_paint(PaintSource::Texture, [false, true], None, None),
        None
    );
    let mut appearance = [[0.; 4]; 10];
    appearance[4][3] = 1.;
    assert_eq!(
        mesh.direct_paint(PaintSource::Texture, [false; 2], Some(&appearance), None),
        Some(DirectPaint::Rgba)
    );
    for (field, value) in [
        ((4, 3), 2.),
        ((4, 3), 3.),
        ((4, 3), 4.),
        ((5, 3), 1.),
        ((7, 3), 1.),
    ] {
        let mut styled = appearance;
        styled[field.0][field.1] = value;
        assert_eq!(
            mesh.direct_paint(PaintSource::Texture, [false; 2], Some(&styled), None),
            None
        );
        let direct = mesh.direct_paint(
            PaintSource::Texture,
            [false; 2],
            Some(&styled),
            Some(TextureFormat::Bc1Rgb),
        );
        assert_eq!(mesh.opaque_paint(direct), None);
    }
    // One regional vertex is sufficient to reject the whole original draw.
    // In particular, do not infer eligibility from the first vertex.
    mesh.vertices[3].source_window = [0.25, 0.25, 0.5, 0.5];
    assert_eq!(
        mesh.direct_paint(PaintSource::Texture, [false; 2], None, None),
        None
    );
    let layout = TextureLayout {
        logical_size: [3, 2],
        content_size: [3, 2],
        storage_size: [4, 4],
    };
    ImageSampling::with_layout(None, layout, [false; 2]).apply(&mut mesh.vertices);
    for (format, expected) in [
        (None, DirectPaint::RegionalRgba),
        (Some(TextureFormat::Bc1Rgb), DirectPaint::RegionalBc1),
        (Some(TextureFormat::Bc3Rgba), DirectPaint::RegionalBc3),
    ] {
        assert_eq!(
            mesh.direct_paint(PaintSource::Texture, [false; 2], None, format),
            Some(expected)
        );
        assert_eq!(
            mesh.opaque_paint(Some(expected)),
            (expected == DirectPaint::RegionalBc1).then_some(OpaquePaint::RegionalBc1)
        );
    }
    ImageSampling::with_layout(None, layout, [true, false]).apply(&mut mesh.vertices);
    assert_eq!(
        mesh.direct_paint(PaintSource::Texture, [false; 2], None, None),
        None
    );
}
#[test]
fn atlas_whole_view_fast_path_keeps_crop_and_padded_sampling_boundaries() {
    use reel_core::texture::TextureLayout;
    let padded = TextureLayout {
        logical_size: [7, 5],
        content_size: [7, 5],
        storage_size: [8, 8],
    };
    let original = ImageSampling::with_layout(None, padded, [true; 2]).window();
    assert_ne!(original, [0.; 4]);
    assert_eq!(
        ImageSampling::for_image(None, padded, [0.; 2], [true; 2], false).window(),
        original,
        "standalone padded images retain regional repeat and pad filtering"
    );
    let layout = TextureLayout {
        storage_size: [16, 16],
        ..padded
    };
    let origin = [2. / 16., 3. / 16.];
    let mut appearance = [[0.; 4]; 10];
    appearance[9] = super::super::appearance::view_bounds(layout, [2, 3], [false; 2]);
    let whole = ImageSampling::for_image(None, layout, origin, [false; 2], true).window();
    assert_eq!(whole, appearance[9]);
    assert_eq!(
        direct_paint(
            PaintSource::Texture,
            [false; 2],
            Some(&appearance),
            None,
            [whole].into_iter()
        ),
        Some(DirectPaint::RegionalRgba)
    );
    let crop = Some(Rect::new(-0.25, 0., 7., 5.));
    let cropped = ImageSampling::for_image(crop, layout, origin, [true; 2], true).window();
    assert_eq!(
        cropped,
        ImageSampling::with_origin(crop, layout, origin, [true; 2]).window()
    );
    assert_ne!(cropped, [0.; 4]);
    let unsafe_direct = ImageSampling::for_image(crop, layout, origin, [false; 2], true).window();
    assert_eq!(
        direct_paint(
            PaintSource::Texture,
            [false; 2],
            Some(&appearance),
            None,
            [unsafe_direct].into_iter()
        ),
        None,
        "out-of-view crops still require the material view clamp"
    );
    assert_eq!(
        ImageSampling::for_image(None, layout, origin, [true; 2], true).window(),
        [0.; 4]
    );
    assert_eq!(
        super::super::appearance::view_bounds(TextureLayout::identity([4, 4]), [0; 2], [true; 2]),
        [0.; 4]
    );
}
use reel_ui::core::Widget;
#[test]
fn rectangle_clip_preserves_triangle_area_and_affine_attributes() {
    let limits = super::super::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let local = Budgets::new(limits);
    let allocation = || Allocation::new(&budgets, &local, limits.transient_bytes, 1 << 20);
    let mut mesh = Mesh::new(allocation());
    mesh.quad(Rect::new(-2., -2., 2., 2.), Rect::new(0., 0., 1., 1.))
        .unwrap();
    for vertex in &mut mesh.vertices {
        vertex.color = [vertex.uv[0], vertex.uv[1], 0.25, 0.5];
        vertex.source_window = [0.1, 0.2, -0.5, 0.75];
    }
    let clip = RectClip {
        bounds: [-0.5, -0.25, 1., 0.75],
    };
    let output = mesh.clipped(clip, allocation()).unwrap().unwrap();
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
    assert!(output.clipped(clip, allocation()).unwrap().is_none());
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
        mesh.clipped(
            RectClip {
                bounds: [3., 3., 4., 4.]
            },
            allocation()
        )
        .unwrap()
        .unwrap()
        .indices
        .is_empty()
    );
    assert_eq!(mesh.vertices.len(), 4);
    drop(output);
    drop(mesh);
    assert_eq!(budgets.transient.usage().bytes, 0);
}
#[test]
fn rectangle_clip_boundary_vertices_do_not_duplicate_intersections() {
    let limits = super::super::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let local = Budgets::new(limits);
    let allocation = || Allocation::new(&budgets, &local, limits.transient_bytes, 1 << 20);
    let mut mesh = Mesh::new(allocation());
    let clip = RectClip {
        bounds: [-1., -1., 1., 1.],
    };
    mesh.quad(Rect::new(-2., -2., 1., 1.), Rect::new(0., 0., 1., 1.))
        .unwrap();
    let clipped = mesh.clipped(clip, allocation()).unwrap().unwrap();
    assert_eq!(clipped.vertices.len(), 6);
    assert_eq!(clipped.indices.len(), 6);
    for triangle in clipped.indices.as_chunks::<3>().0 {
        let positions = triangle.map(|i| clipped.vertices[i as usize].position);
        assert_ne!(positions[0], positions[1]);
        assert_ne!(positions[1], positions[2]);
        assert_ne!(positions[0], positions[2]);
    }
    let mut large = Mesh::new(allocation());
    let extent = f64::from(f32::MAX);
    large
        .quad(Rect::new(-extent, -extent, extent, extent), Rect::ZERO)
        .unwrap();
    let clipped = large.clipped(clip, allocation()).unwrap().unwrap();
    assert!(clipped.vertices.iter().all(|vertex| {
        vertex
            .position
            .iter()
            .chain(&vertex.uv)
            .all(|value| value.is_finite())
    }));
}
#[test]
fn image_quads_preserve_order_crop_transforms_and_alpha() {
    let limits = super::super::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let local = Budgets::new(limits);
    let mut mesh = Mesh::new(Allocation::new(
        &budgets,
        &local,
        limits.transient_bytes,
        1 << 20,
    ));
    let at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
    };
    let bounds = Rect::new(2., 4., 6., 8.);
    let uv = Affine::scale_non_uniform(0.1, 0.2) * Affine::translate((-2., -4.));
    mesh.image_quad(
        bounds,
        Affine::translate((10., 20.)),
        uv,
        [100, 100],
        ImagePaint {
            color: [0.25; 4],
            sampling: ImageSampling::new(Some(Rect::new(0., 0., 4., 4.)), [10, 10], [false; 2]),
        },
        at,
    )
    .unwrap();
    mesh.image_quad(
        bounds,
        Affine::scale(2.),
        uv,
        [100, 100],
        ImagePaint {
            color: [0.75; 4],
            sampling: ImageSampling::new(Some(Rect::new(4., 0., 8., 4.)), [10, 10], [true, false]),
        },
        at,
    )
    .unwrap();
    assert_eq!(mesh.indices, [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
    assert_eq!(mesh.vertices[0].position, [-0.76, 0.52]);
    assert_eq!(mesh.vertices[4].position, [-0.92, 0.84]);
    assert_eq!(mesh.vertices[0].uv, [0., 0.]);
    assert_eq!(mesh.vertices[2].uv, [0.4, 0.8]);
    assert!(
        mesh.vertices[..4]
            .iter()
            .all(|v| v.source_window == [0., 0., 0.4, 0.4])
    );
    assert!(
        mesh.vertices[4..]
            .iter()
            .all(|v| v.source_window == [0.4, 0., -0.4, 0.4])
    );
    assert_eq!(
        size_of::<Vertex>(),
        48,
        "sampling windows have fixed per-vertex cost"
    );
    assert!(mesh.vertices[..4].iter().all(|v| v.color == [0.25; 4]));
    assert!(mesh.vertices[4..].iter().all(|v| v.color == [0.75; 4]));
    drop(mesh);
    assert_eq!(budgets.transient.usage().bytes, 0);
    assert_eq!(local.transient.usage().bytes, 0);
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
