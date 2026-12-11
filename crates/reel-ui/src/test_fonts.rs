use crate::peniko::Blob;

pub(crate) fn weight_regular() -> Blob<u8> {
    Blob::from(include_bytes!("../../../tests/fixtures/font-weight/400.ttf").to_vec())
}

pub(crate) fn latin() -> Blob<u8> {
    Blob::from(
        include_bytes!(
            "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        )
        .to_vec(),
    )
}

pub(crate) fn shaping() -> Blob<u8> {
    Blob::from(
        include_bytes!("../../../tests/fixtures/fonts/reel-shaping/ReelShaping-Regular.ttf")
            .to_vec(),
    )
}
