use super::*;
fn source_wire(source: &[u8], declared: usize) -> Vec<u8> {
    let packed = lz4_flex::block::compress(source);
    let mut wire = Vec::new();
    for value in [0u32, declared as u32, packed.len() as u32] {
        wire.extend_from_slice(&value.to_le_bytes());
    }
    wire.extend(packed);
    wire
}
fn source_reader(wire: &[u8], limits: Limits) -> Reader<'_> {
    let mut reader = Reader::new(wire, limits);
    reader.counts[0] = 1;
    reader
}

#[test]
fn verified_encoding_uses_the_canonical_size_and_keeps_output_limits() {
    let mut package = super::super::fixtures::helper_native();
    package.sources[0].text.push_str(&"中文🎬\n".repeat(4096));
    let limits = Limits::default();
    let program = super::super::verify(package, limits).unwrap();
    let stats = program.stats();
    let encoded = program.encode(limits).unwrap();
    let actual_size = encoded.as_bytes().len();
    assert_eq!(
        encoded.as_bytes(),
        encode(program.package(), limits).unwrap()
    );
    assert_eq!(
        VerifiedProgram::decode(encoded.as_bytes(), limits)
            .unwrap()
            .package()
            .sources,
        program.package().sources
    );
    for tight in [
        Limits {
            max_bytes: actual_size - 1,
            ..limits
        },
        Limits {
            max_work: actual_size as u64 - 1,
            ..limits
        },
        Limits {
            max_records: stats.records as u32 - 1,
            ..limits
        },
    ] {
        assert_eq!(
            encode_verified(&program, tight).unwrap_err().kind,
            ErrorKind::Limit
        );
    }
}

#[test]
fn compressed_sources_admit_expanded_bytes_and_work_before_allocation() {
    let source = "中文🎬\n".repeat(4096);
    let wire = source_wire(source.as_bytes(), source.len());
    assert!(wire.len() < source.len() / 10);
    let mut tight = source_reader(
        &wire,
        Limits {
            max_allocation_bytes: source.len() - 1,
            ..Limits::default()
        },
    );
    let allocation = allocation_counter::measure(|| {
        assert_eq!(
            SourceFile::get(&mut tight).unwrap_err().kind,
            ErrorKind::Limit
        );
    });
    assert!(allocation.bytes_max < source.len() as u64);
    let mut tight_work = source_reader(
        &wire,
        Limits {
            max_work: (source.len() * 2) as u64,
            ..Limits::default()
        },
    );
    assert_eq!(
        SourceFile::get(&mut tight_work).unwrap_err().kind,
        ErrorKind::Limit
    );
    assert_eq!(
        SourceFile::get(&mut source_reader(&wire, Limits::default()))
            .unwrap()
            .text,
        source
    );
}

#[test]
fn compressed_source_rejects_wrong_lengths_trailing_data_and_invalid_utf8() {
    let read_source = |wire: &[u8]| {
        let mut reader = source_reader(wire, Limits::default());
        SourceFile::get(&mut reader)
    };
    for wire in [
        source_wire(b"hello", 4),
        source_wire(b"hello", 6),
        source_wire(&[0xff], 1),
    ] {
        assert_eq!(read_source(&wire).unwrap_err().kind, ErrorKind::Encoding);
    }
    let mut trailing = source_wire(b"hello", 5);
    trailing.push(0);
    let length = u32::from_le_bytes(trailing[8..12].try_into().unwrap()) + 1;
    trailing[8..12].copy_from_slice(&length.to_le_bytes());
    assert_eq!(
        read_source(&trailing).unwrap_err().kind,
        ErrorKind::Encoding
    );
    assert!(read_source(&source_wire(b"", 0)).unwrap().text.is_empty());
    assert_eq!(
        read_source(&source_wire(b"hello", 5)).unwrap().text,
        "hello"
    );
}
