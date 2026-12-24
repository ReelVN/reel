//! Camera properties use the normal host property graph and action runner.
use super::*;
use reel_ui::stage::CameraView;

#[derive(aside_host::Properties)]
pub(in crate::aside) enum CameraField {
    /// World-space horizontal coordinate centered in the viewport.
    #[aside(name = "camera_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    X,
    /// World-space vertical coordinate centered in the viewport.
    #[aside(name = "camera_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Y,
    /// Positive magnification centered in the viewport.
    #[aside(name = "zoom", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_zoom, animatable)]
    Zoom,
    /// Clockwise camera rotation in degrees. The scene rotates the opposite way.
    #[aside(name = "camera_rotation", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Rotation,
    /// Move the camera toward positive plane distances.
    #[aside(name = "camera_z", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Z,
    /// Perspective of a plane at this distance is one before applying zoom.
    #[aside(name = "focal_length", ty = Any, doc_type = aside_host::source::number(), default = 600, validate = validate_zoom, animatable)]
    FocalLength,
}

#[derive(aside_host::Properties)]
pub(in crate::aside) enum PlaneField {
    /// Distance along the camera axis before moving the camera.
    #[aside(name = "distance", ty = Any, doc_type = aside_host::source::number(), default = 600, validate = validate_number, animatable)]
    Distance,
}
fn zoom(heap: &Heap, value: Value) -> Result<f64, HeapError> {
    match number(heap, value) {
        Ok(value) if value > 0. => Ok(value),
        _ => Err(HeapError::TypeMismatch),
    }
}
fn validate_zoom(heap: &Heap, value: Value) -> Result<(), HeapError> {
    zoom(heap, value).map(|_| ())
}
pub(super) fn kind(heap: &Heap, fields: Value) -> Result<NodeKind, AdapterError> {
    let get = |field: CameraField| -> Result<Value, HeapError> {
        Ok(heap.dict_entry(fields, field.index() as u32)?.1)
    };
    Ok(NodeKind::Camera(CameraView {
        x: number(heap, get(CameraField::X)?)?,
        y: number(heap, get(CameraField::Y)?)?,
        zoom: zoom(heap, get(CameraField::Zoom)?)?,
        rotation: number(heap, get(CameraField::Rotation)?)?,
        z: number(heap, get(CameraField::Z)?)?,
        focal_length: zoom(heap, get(CameraField::FocalLength)?)?,
    }))
}
pub(super) fn plane_kind(heap: &Heap, fields: Value) -> Result<NodeKind, AdapterError> {
    let distance = number(
        heap,
        heap.dict_entry(fields, PlaneField::Distance.index() as u32)?
            .1,
    )?;
    Ok(NodeKind::CameraPlane { distance })
}
