use crate::SampleFormat;

mod sealed {
    pub trait Sealed {}
}
/// Device conversion types for finite PCM. The output converter replaces
/// nonfinite source samples with silence before mapping device channels.
pub trait DeviceSample: sealed::Sealed + Copy {
    const FORMAT: SampleFormat;
    fn from_pcm(value: f32) -> Self;
}
macro_rules! sample {
    ($t:ty, $format:ident, $convert:expr) => {
        impl sealed::Sealed for $t {}
        impl DeviceSample for $t {
            const FORMAT: SampleFormat = SampleFormat::$format;
            fn from_pcm(value: f32) -> Self {
                ($convert)(value)
            }
        }
    };
}
sample!(f32, F32, |v: f32| v);
sample!(f64, F64, |v: f32| f64::from(v));
sample!(i16, I16, |v: f32| if v <= -1.0 {
    i16::MIN
} else {
    (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
});
sample!(u16, U16, |v: f32| if v < 0.0 {
    ((v.clamp(-1.0, 0.0) + 1.0) * 32768.0).round() as u16
} else {
    (32768.0 + v.clamp(0.0, 1.0) * 32767.0).round() as u16
});
sample!(i32, I32, |v: f32| if v <= -1.0 {
    i32::MIN
} else {
    (f64::from(v.clamp(-1.0, 1.0)) * f64::from(i32::MAX)).round() as i32
});
