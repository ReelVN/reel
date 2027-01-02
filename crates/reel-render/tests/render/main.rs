#[allow(dead_code, reason = "shared UI fixture")]
#[path = "../../../reel-ui/tests/support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared frame compiler fixture")]
#[path = "../../../reel-ui/tests/support/r01_fixture.rs"]
mod r01_fixture;

#[cfg(feature = "gpu-tests")]
mod clip_submission;
mod effect_submission;
#[cfg(feature = "gpu-tests")]
mod gpu_correctness;
#[cfg(feature = "gpu-tests")]
mod gpu_pixels;
#[cfg(feature = "gpu-tests")]
mod mask_dag_submission;
#[cfg(feature = "gpu-tests")]
mod texture_retirement_submission;
