//! Decode large strided textures into private, whole pages in the process MAIN heap.
use reel_core::budget::OwnedBytes;
#[cfg(any(all(feature = "gxm", target_os = "vita"), all(test, feature = "wgpu")))]
use reel_ui::resources::ImageDescriptor;

#[cfg(all(feature = "gxm", target_os = "vita"))]
use vita_native::graphics as native;

const PAGE: usize = 4096;

// vita-native f5b7243 allocates payloads at least half an arena in dedicated
// MAIN blocks. Keep smaller sprites in the shared heap and texture arenas.
fn dedicated([width, height]: [u32; 2]) -> bool {
    u64::from(width) * u64::from(height) >= (512 << 10) / 4
}

pub(crate) fn importable(size: [u32; 2]) -> bool {
    size[0].is_multiple_of(4) && dedicated(size)
}

/// Keep up to three transparent columns for a 16-byte stride. The rectangle
/// stays inside the scaled canvas and never loses a visible pixel.
pub fn trim_span(canvas: u32, left: u32, width: u32, height: u32) -> (u32, u32) {
    let aligned = width.next_multiple_of(4);
    if dedicated([width, height]) && aligned <= canvas && aligned <= 4096 {
        (left.min(canvas - aligned), aligned)
    } else {
        (left, width)
    }
}

/// Physical allocation for an admitted RGBA texture, including any alignment slack.
pub fn artwork_capacity(size: [u32; 2]) -> usize {
    let bytes = size[0] as usize * size[1] as usize * 4;
    if importable(size) {
        bytes.next_multiple_of(PAGE) + PAGE - 1
    } else {
        bytes
    }
}

/// Initialize the reserved allocation and expose only the packed image to the decoder.
pub fn artwork_output(mut output: OwnedBytes, size: [u32; 2]) -> OwnedBytes {
    let bytes = output.append_zeroed(output.capacity());
    if !importable(size) {
        return output;
    }
    let start = bytes.as_ptr().align_offset(PAGE);
    let len = size[0] as usize * size[1] as usize * 4;
    output
        .into_slice(start..start + len)
        .expect("admitted page-aligned RGBA")
}

#[cfg(any(all(feature = "gxm", target_os = "vita"), all(test, feature = "wgpu")))]
pub(crate) fn has_private_pages(bytes: &OwnedBytes) -> bool {
    let data = bytes.as_slice();
    data.as_ptr().align_offset(PAGE) == 0
        && data.len().next_multiple_of(PAGE) - data.len() <= bytes.remaining()
}

/// Apply the same transfer function as the ordinary upload without allocating
/// a second surface. The cursor advances only over complete converted rows.
#[cfg(any(all(feature = "gxm", target_os = "vita"), all(test, feature = "wgpu")))]
pub(crate) fn convert(
    pixels: &mut OwnedBytes,
    descriptor: ImageDescriptor,
    row: &mut u32,
    quota: &mut u64,
) -> bool {
    let [width, height] = descriptor.layout.storage_size;
    let pitch = width as usize * 4;
    let rows = quota.div_ceil(pitch as u64).min(u64::from(height - *row)) as u32;
    let end = *row + rows;
    let bytes = &mut pixels.as_mut_slice()[*row as usize * pitch..end as usize * pitch];
    for pixel in bytes.as_chunks_mut::<4>().0 {
        *pixel = crate::common::resources::rgba8(
            pixel,
            descriptor.encoding,
            descriptor.alpha_type,
            false,
        );
    }
    *quota = quota.saturating_sub(bytes.len() as u64);
    *row = end;
    end == height
}

#[cfg(all(feature = "gxm", target_os = "vita"))]
pub(crate) fn import(
    device: &native::Context,
    pixels: OwnedBytes,
    size: [u32; 2],
) -> Result<native::Texture, native::Error> {
    use std::sync::Arc;
    assert!(has_private_pages(&pixels));
    let owner = Arc::new(pixels);
    let rgba = owner.as_slice();
    let capacity = rgba.len().next_multiple_of(PAGE);
    // SAFETY: the process allocator uses ordinary MAIN. The transferred, private
    // page range was checked by has_private_pages and is fully inside the one
    // allocation. Conversion is finished. Only immutable readers can retain it.
    // The device keeps the owner (and its charge) until the final unmap.
    #[allow(unsafe_code)]
    let memory = unsafe {
        native::SampledMemory::new(
            rgba.as_ptr() as usize,
            capacity as u32,
            Box::new(owner.clone()),
        )?
    };
    device.import_rgba(&memory, rgba, size)
}

#[cfg(all(test, feature = "wgpu"))]
#[test]
fn large_image_moves_once_and_recovery_preserves_the_source() {
    use reel_core::{
        budget::{BudgetPool, Domain},
        identity::{AssetKey, ContentVersion, ResourceVersion},
        texture::{ColorEncoding, ImageLayout},
    };
    use reel_ui::{peniko::ImageAlphaType, resources::ResourceLease};

    assert!(importable([960, 540]));
    assert!(!importable([32, 32]));
    assert_eq!(trim_span(960, 7, 953, 540), (4, 956));
    assert_eq!(trim_span(953, 0, 953, 540), (0, 953));
    let size = [1028, 513];
    let capacity = artwork_capacity(size);
    let cpu = BudgetPool::new(capacity as u64);
    let gpu = BudgetPool::new(capacity as u64);
    let descriptor = ImageDescriptor {
        layout: ImageLayout::identity(size),
        encoding: ColorEncoding::Srgb,
        alpha_type: ImageAlphaType::Alpha,
    };
    let version = ResourceVersion {
        key: AssetKey("layer".into()),
        version: ContentVersion([5; 32]),
    };
    let decode = || {
        let mut output = artwork_output(
            OwnedBytes::with_capacity(capacity, &cpu, Domain::Image).unwrap(),
            size,
        );
        output.as_mut_slice().fill(128);
        let image = ResourceLease::from_decoded(version.clone(), descriptor, output).unwrap();
        image.permit_pixel_reload();
        image
    };
    let image = decode();
    let reader = image.read_pixels().unwrap();
    let address = reader.bytes().as_ptr();
    assert!(image.take_decoded_pixels().is_none());
    drop(reader);
    let mut pixels = image.take_decoded_pixels().unwrap();
    assert!(has_private_pages(&pixels));
    pixels.transfer_to(&gpu, Domain::Texture).unwrap();
    assert_eq!(pixels.as_slice().as_ptr(), address);
    assert_eq!(cpu.usage().bytes, 0);
    let mut row = 0;
    assert!(!convert(&mut pixels, descriptor, &mut row, &mut (2 << 20)));
    assert!(convert(&mut pixels, descriptor, &mut row, &mut (2 << 20)));
    assert!(
        pixels
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [28, 28, 28, 128])
    );
    drop(pixels);
    assert_eq!(gpu.usage().bytes, 0);
    image.restore_pixels(&decode()).unwrap();
    assert_eq!(image.read_pixels().unwrap().bytes()[0], 128);
    assert!(image.take_decoded_pixels().is_some());
}
