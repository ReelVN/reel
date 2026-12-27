//! Static WebP at the native FFI boundary. libwebp is built from the pinned
//! libwebp-sys source distribution, including its BSD license and patent grant.
#![cfg(not(target_arch = "wasm32"))]

use libwebp_sys as sys;

/// A static image with its original encoded storage. No decoded plane is held here.
pub struct Decoder<B> {
    data: B,
    size: [u32; 2],
}

impl<B: AsRef<[u8]>> Decoder<B> {
    /// Inspect the encoded image and reject animations before reserving pixels.
    pub fn open(data: B) -> Result<Self, &'static str> {
        let bytes = data.as_ref();
        let mut info = std::mem::MaybeUninit::zeroed();
        // SAFETY: libwebp borrows this slice synchronously and initializes the
        // feature record on success. Neither address escapes the call.
        let info = unsafe {
            let status = sys::WebPGetFeatures(bytes.as_ptr(), bytes.len(), info.as_mut_ptr());
            if status != sys::VP8StatusCode::VP8_STATUS_OK {
                return Err("invalid WebP header");
            }
            info.assume_init()
        };
        if info.has_animation != 0 {
            return Err("image sources must be static WebP");
        }
        Ok(Self {
            data,
            size: [info.width as u32, info.height as u32],
        })
    }

    /// Dimensions of the stored raster in pixels.
    pub fn dimensions(&self) -> [u32; 2] {
        self.size
    }

    /// Decode straight RGBA8 rows directly into an exclusively owned buffer.
    pub fn decode(self, pixels: &mut [u8]) -> Result<(), &'static str> {
        let bytes = self.data.as_ref();
        let [width, height] = self.size;
        let stride = width * 4;
        if pixels.len() as u64 != u64::from(stride) * u64::from(height) {
            return Err("WebP output size mismatch");
        }
        // SAFETY: decoded WebP dimensions fit a signed row stride, the input
        // and output are disjoint and live for the call, and libwebp receives
        // the exact capacity of the writable slice. It retains neither buffer.
        let result = unsafe {
            sys::WebPDecodeRGBAInto(
                bytes.as_ptr(),
                bytes.len(),
                pixels.as_mut_ptr(),
                pixels.len(),
                stride as i32,
            )
        };
        if result.is_null() {
            Err("WebP decode failed")
        } else {
            Ok(())
        }
    }
}

#[cfg(feature = "encode")]
mod encode;
#[cfg(feature = "encode")]
pub use encode::encode;
