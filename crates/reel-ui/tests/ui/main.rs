#[allow(dead_code, reason = "shared UI test support")]
#[path = "../support/mod.rs"]
mod support;
use support::fixture;
#[allow(dead_code, reason = "shared real R01 fixtures")]
#[path = "../support/r01_fixture.rs"]
mod r01_fixture;

mod contracts;
mod feedback;
mod input;
mod r01;
mod resource_image_parity;
mod sprites;
