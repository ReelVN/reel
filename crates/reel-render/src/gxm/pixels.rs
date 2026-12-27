//! Decode large strided textures into private, whole pages in the process MAIN heap.
use reel_core::budget::OwnedBytes;
#[cfg(any(all(feature = "gxm", target_os = "vita"), all(test, feature = "wgpu")))]
use reel_ui::resources::ImageDescriptor;

#[cfg(all(feature = "gxm", target_os = "vita"))]
use vita_native::graphics as native;

#[path = "artwork_layout.rs"]
mod layout;
use layout::PAGE;
pub(crate) use layout::importable;
pub use layout::artwork_capacity;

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
pub(crate) fn has_private_pages(bytes: &OwnedBytes, size: [u32; 2]) -> bool {
    let data = bytes.as_slice();
    data.as_ptr().align_offset(PAGE) == 0
        && layout::mapped_bytes(size) <= data.len() + bytes.remaining()
}

/// Apply the same transfer function as the ordinary upload without allocating
/// a second surface. The cursor advances only over complete converted rows.
#[cfg(any(all(feature = "gxm", target_os = "vita"), all(test, feature = "wgpu")))]
pub(crate) fn convert(
    pixels: &mut OwnedBytes,
    descriptor: ImageDescriptor,
    mapped: bool,
    row: &mut u32,
    quota: &mut u64,
) -> bool {
    let [width, height] = descriptor.layout.storage_size;
    let packed = width as usize * 4;
    let pitch = if mapped { layout::pitch(width) } else { packed };
    let rows = (*quota / pitch as u64).max(1).min(u64::from(height - *row)) as u32;
    let end = *row + rows;
    let linear = |pixel: &mut [u8; 4]| {
        *pixel = crate::common::resources::rgba8(pixel, descriptor.encoding, descriptor.alpha_type);
    };
    if pitch == packed {
        let bytes = &mut pixels.as_mut_slice()[*row as usize * pitch..end as usize * pitch];
        bytes.as_chunks_mut::<4>().0.iter_mut().for_each(linear);
    } else {
        // Grow rows backwards in their own reservation. Padding repeats the
        // edge so linear filtering sees the same clamp as a tight texture.
        if *row == 0 {
            pixels.append_zeroed((pitch - packed) * height as usize);
        }
        let bytes = pixels.as_mut_slice();
        for y in ((height - end) as usize..(height - *row) as usize).rev() {
            bytes.copy_within(y * packed..(y + 1) * packed, y * pitch);
            let row = bytes[y * pitch..(y + 1) * pitch].as_chunks_mut::<4>().0;
            let (visible, padding) = row.split_at_mut(width as usize);
            visible.iter_mut().for_each(linear);
            padding.fill(visible[width as usize - 1]);
        }
    }
    *quota = quota.saturating_sub(rows as u64 * pitch as u64);
    *row = end;
    end == height
}

#[cfg(all(feature = "gxm", target_os = "vita"))]
pub(crate) fn import(
    device: &native::Context,
    owner: &std::sync::Arc<OwnedBytes>,
    size: [u32; 2],
    encoding: reel_ui::resources::ColorEncoding,
) -> Result<native::Texture, native::Error> {
    assert!(has_private_pages(owner, size));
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
    let texture = device.import_rgba(&memory, rgba, [size[0].next_multiple_of(4), size[1]])?;
    match encoding {
        reel_ui::resources::ColorEncoding::Srgb => device.srgb_texture_view(&texture),
        reel_ui::resources::ColorEncoding::Linear => Ok(texture),
    }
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
    let size = [1025, 513];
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
        for (y, row) in output.as_mut_slice().chunks_exact_mut(1025 * 4).enumerate() {
            row.fill(128);
            row[1024 * 4..].copy_from_slice(&[255, 0, 0, y as u8]);
        }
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
    assert!(has_private_pages(&pixels, size));
    pixels.transfer_to(&gpu, Domain::Texture).unwrap();
    assert_eq!(pixels.as_slice().as_ptr(), address);
    assert_eq!(cpu.usage().bytes, 0);
    let mut row = 0;
    assert!(!convert(
        &mut pixels,
        descriptor,
        true,
        &mut row,
        &mut (2 << 20)
    ));
    assert!(convert(
        &mut pixels,
        descriptor,
        true,
        &mut row,
        &mut (2 << 20)
    ));
    assert_eq!(pixels.as_slice().as_ptr(), address);
    assert_eq!(pixels.as_slice().len(), 1028 * 513 * 4);
    for (y, row) in pixels.as_slice().chunks_exact(1028 * 4).enumerate() {
        let pixels = row.as_chunks::<4>().0;
        assert!(pixels[..1024].iter().all(|p| *p == [93, 93, 93, 128]));
        let edge = crate::common::resources::rgba8(
            &[255, 0, 0, y as u8],
            descriptor.encoding,
            descriptor.alpha_type,
        );
        assert_eq!(pixels[1024..], [edge; 4]);
    }
    drop(pixels);
    assert_eq!(gpu.usage().bytes, 0);
    image.restore_pixels(&decode()).unwrap();
    assert_eq!(image.read_pixels().unwrap().bytes()[0], 128);
    assert!(image.take_decoded_pixels().is_some());
}
