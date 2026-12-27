use super::sys;
use std::io::{self, Write};

struct Encoded(sys::WebPMemoryWriter);

impl Drop for Encoded {
    fn drop(&mut self) {
        // SAFETY: the initialized writer has exactly one owner. This releases
        // libwebp's allocation after the last borrow, including on output error.
        unsafe { sys::WebPMemoryWriterClear(&mut self.0) };
    }
}

/// Write a static image from packed RGBA8 rows. Omit quality to preserve all
/// four channels, or select 0..=100 for lossy color and lossless alpha.
/// Returns the encoded byte count, excluding any application header.
pub fn encode(
    pixels: &[u8],
    [width, height]: [u32; 2],
    quality: Option<u8>,
    output: &mut dyn Write,
) -> io::Result<u64> {
    let valid = 1..=sys::WEBP_MAX_DIMENSION;
    if !valid.contains(&width)
        || !valid.contains(&height)
        || pixels.len() != width as usize * height as usize * 4
    {
        return Err(io::Error::other("invalid WebP raster dimensions"));
    }
    let mut config = sys::WebPConfig::new().map_err(|_| io::Error::other("WebP config"))?;
    config.lossless = i32::from(quality.is_none());
    config.exact = config.lossless;
    config.quality = f32::from(quality.unwrap_or(75));
    config.method = 4;
    config.alpha_quality = 100;
    let mut picture = sys::WebPPicture::new().map_err(|_| io::Error::other("WebP picture"))?;
    picture.use_argb = 1;
    picture.width = width as i32;
    picture.height = height as i32;
    // SAFETY: zeroing covers the reserved words too. The initialized writer
    // only moves before its address is installed in the picture.
    let mut encoded = unsafe {
        let mut writer = std::mem::MaybeUninit::zeroed();
        sys::WebPMemoryWriterInit(writer.as_mut_ptr());
        Encoded(writer.assume_init())
    };
    picture.writer = Some(sys::WebPMemoryWrite);
    picture.custom_ptr = std::ptr::from_mut(&mut encoded.0).cast();
    // SAFETY: the bounds above cover all rows at this stride. Import copies
    // the input. The picture is freed once on success or either failure.
    let ok = unsafe {
        let ok = sys::WebPPictureImportRGBA(&mut picture, pixels.as_ptr(), picture.width * 4) != 0
            && sys::WebPEncode(&config, &mut picture) != 0;
        sys::WebPPictureFree(&mut picture);
        ok
    };
    if !ok {
        return Err(io::Error::other(format!(
            "WebP encode failed: {:?}",
            picture.error_code
        )));
    }
    // SAFETY: a successful encode owns a nonempty initialized byte span in
    // the C writer. The borrowed slice is consumed before the writer drops.
    let bytes = unsafe { std::slice::from_raw_parts(encoded.0.mem, encoded.0.size) };
    output.write_all(bytes)?;
    Ok(bytes.len() as u64)
}
