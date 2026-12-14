use super::*;
fn source_wire(source: &[u8], declared: usize) -> Vec<u8> {
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(source, 1);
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
    reader.materialize = true;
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
    assert_eq!(encoded.as_bytes().len(), stats.encoded_bytes);
    assert_eq!(
        encoded.as_bytes(),
        encode(program.package(), limits).unwrap()
    );
    assert_eq!(
        decode(encoded.as_bytes(), limits).unwrap().sources,
        program.package().sources
    );
    for tight in [
        Limits {
            max_bytes: stats.encoded_bytes - 1,
            ..limits
        },
        Limits {
            max_work: stats.encoded_bytes as u64 - 1,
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
fn verified_debug_decode_admits_source_wire_extent_and_remeasures_canonical_output() {
    let mut package = super::super::fixtures::helper_native();
    assert_eq!(package.sources.len(), 1);
    package.sources[0].text.push_str(&"中文🎬\n".repeat(4096));
    let limits = Limits::default();
    let program = super::super::verify(package, limits).unwrap();
    let canonical = program.encode(limits).unwrap();
    let canonical_bytes = canonical.as_bytes();
    let (_, source_extent) = decode_with_source_extent(canonical_bytes, limits).unwrap();

    let source = &program.package().sources[0].text;
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(source.as_bytes(), 0);
    // Keep the count, path and expanded length. Replace the zlib stream and its length.
    let packed_size_field = canonical_bytes.len() - source_extent + 3 * size_of::<u32>();
    let mut wire = canonical_bytes[..packed_size_field].to_vec();
    wire.extend_from_slice(&(packed.len() as u32).to_le_bytes());
    wire.extend_from_slice(&packed);
    let total_size = u32::try_from(wire.len()).unwrap().to_le_bytes();
    let total_size_field = MAGIC.len() + 3 * size_of::<u32>() + size_of::<u64>();
    wire[total_size_field..total_size_field + size_of::<u32>()].copy_from_slice(&total_size);
    assert!(wire.len() > canonical_bytes.len());

    let decoded = VerifiedProgram::decode(&wire, limits).unwrap();
    assert_eq!(decoded.stats().encoded_bytes, wire.len());
    assert_eq!(decoded.stats().records, program.stats().records);
    assert_eq!(decoded.package().sources[0].text, *source);
    assert_eq!(
        decoded.snapshot_identity(),
        decoded_identity(&wire, limits).unwrap()
    );
    let reencoded = decoded
        .encode(Limits {
            max_bytes: canonical_bytes.len(),
            ..limits
        })
        .unwrap();
    assert_eq!(reencoded.as_bytes(), canonical_bytes);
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
    let workspace = allocation_counter::measure(|| {
        compressed_source(source.as_bytes(), |_| Ok(())).unwrap();
    });
    assert!(workspace.bytes_max as usize <= compression::COMPRESSION_SCRATCH);
}

#[test]
fn compressed_source_rejects_wrong_lengths_trailing_data_and_invalid_utf8() {
    let mut builder = CodeStoreBuilder::new(CodeLayout::new(1, 0).unwrap()).unwrap();
    builder.append([Ok(Opcode::Return as u32)]).unwrap();
    let store = builder.finish().unwrap();
    let read_source = |wire: &[u8]| {
        let mut reader = source_reader(wire, Limits::default());
        reader.code_store = Some(store.clone());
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
#[test]
fn compressed_code_precharges_construction_workspace_before_inflating() {
    let mut builder = CodeStoreBuilder::new(CodeLayout::new(1, 0).unwrap()).unwrap();
    builder.append([Ok(Opcode::Return as u32)]).unwrap();
    let store = builder.finish().unwrap();
    let mut wire = Vec::new();
    for value in [
        1u32,
        1,
        0,
        store.packed().len() as u32,
        store.packed().len() as u32,
    ] {
        wire.extend_from_slice(&value.to_le_bytes());
    }
    wire.extend_from_slice(store.packed());
    let capacity = CodeStore::planned_capacity_bytes(1, store.packed().len(), 1).unwrap()
        + CodeStore::construction_scratch_bytes();
    let mut rejected = Reader::new(
        &wire,
        Limits {
            max_allocation_bytes: capacity - 1,
            ..Limits::default()
        },
    );
    let allocated = allocation_counter::measure(|| {
        assert_eq!(
            get_code_store(&mut rejected).unwrap_err().kind,
            ErrorKind::Limit
        );
    });
    assert!(rejected.code_scan.is_none());
    assert!(
        allocated.bytes_max < super::super::code_residency::PAGE_BYTES as u64,
        "inflater workspace was allocated before admission"
    );
    let mut admitted = Reader::new(
        &wire,
        Limits {
            max_allocation_bytes: capacity,
            ..Limits::default()
        },
    );
    get_code_store(&mut admitted).unwrap();
    assert_eq!(admitted.allocation, capacity);
    let mut scan = admitted.code_scan.unwrap();
    assert_eq!(scan.function(0, 1, |_, _| Ok(())).unwrap(), 1);
    assert_eq!(
        scan.finish(1)
            .unwrap()
            .cache_stats()
            .resident_capacity_bytes,
        0
    );
}
