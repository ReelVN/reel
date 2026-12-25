use super::*;

#[test]
fn crop_backing_restores_the_original_cache_content_grid() {
    use crate::common::effect_result::{Grid, Raster};
    let crop = Crop {
        logical: [2048, 512],
        physical: None,
        origin: [1024, 0],
        size: [1024, 512],
    };
    let original = Affine::new([1., 0., 0., 1., 0.0625, 0.125]);
    let region = Scissor {
        x: 1200,
        y: 100,
        width: 640,
        height: 300,
    };
    let output = Raster::new(
        Affine::IDENTITY,
        [640, 256],
        [640, 256],
        Scissor::full([640, 256]),
    );
    let physical = Grid::new(
        Raster::new(
            crop.transform(original),
            crop.size,
            crop.size,
            crop.scissor(region),
        ),
        output,
        [0, 1],
    );
    let original = Grid::new(
        Raster::new(original, crop.logical, crop.logical, region),
        output,
        [0, 1],
    );
    assert!(crop.original_grid(physical) == original);
}

#[test]
fn non_power_of_two_edge_clamps_keep_the_original_axis() {
    let crop = Crop::window(
        [1920, 400],
        Scissor {
            x: 4,
            y: 320,
            width: 80,
            height: 80,
        },
    )
    .unwrap();
    assert_eq!(crop.size[1], 400);
    assert!(crop.size[0] < 1920);
    let crop = Crop::window(
        [2048, 512],
        Scissor {
            x: 0,
            y: 0,
            width: 80,
            height: 36,
        },
    )
    .unwrap();
    assert_eq!(crop.size, [128, 64]);
}

#[test]
fn dyadic_windows_keep_the_entire_filter_demand_and_boundaries() {
    for logical in [[1920, 400], [2048, 512], [1024, 576]] {
        for demand in [
            Scissor {
                x: 4,
                y: 4,
                width: 80,
                height: 36,
            },
            Scissor {
                x: logical[0] - 100,
                y: logical[1] - 60,
                width: 80,
                height: 36,
            },
        ] {
            let crop = Crop::window(logical, demand).unwrap();
            assert!(crop.size[0] * crop.size[1] < logical[0] * logical[1]);
            let local = crop.scissor(demand);
            assert!(local.x + local.width <= crop.size[0]);
            assert!(local.y + local.height <= crop.size[1]);
            for (axis, logical) in logical.into_iter().enumerate() {
                assert!((logical / crop.size[axis]).is_power_of_two());
                assert_eq!(logical % crop.size[axis], 0);
                assert_eq!(crop.origin[axis] % crop.size[axis], 0);
            }
        }
    }
    assert!(Crop::window([1920, 400], Scissor::full([1920, 400])).is_none());
    assert!(Crop::window([1920, 400], Scissor::full([1921, 400])).is_none());
}
