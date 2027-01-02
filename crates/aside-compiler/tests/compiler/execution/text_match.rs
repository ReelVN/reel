use super::*;

#[test]
fn typed_short_text_patterns_keep_order_in_a_packed_program() {
    let source = r#"
        fn choose(text: string, earlier: bool) -> int {
            match text {
                "same" if earlier => 3,
                "same" => 6,
                ("界" | "\0") => 8,
                "" => 8,
                "extra" => 0,
                "skip" => 0,
                "unused" => 0,
                "01234567890123456789012345678901234567890123456789012345678901234567890123456789" => 9,
                _ => 0,
            }
        }
        fn main() -> int {
            choose("same", true) + choose("same", false) + choose("界", false)
                + choose("\0", false) + choose("", false) + choose("absent", false)
                + choose("01234567890123456789012345678901234567890123456789012345678901234567890123456789", false)
        }
    "#;
    let compiled = compile_source(source);
    let package = compiled.program.package();
    let main = function_id(package, "main");
    let mut release = package.clone();
    let pool = bc::externalize_text(&mut release).unwrap();
    let pool = bc::TextPool::new(release.text_pool.unwrap(), move |pos, len| {
        Ok(pool[pos as usize..][..len].to_vec())
    });
    let bytes = bc::encode(&release, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&bytes, bc::Limits::default())
        .unwrap()
        .bind_text_pool(pool)
        .unwrap();
    let mut vm = load_initialized(program, compiled.entry, false);
    let task = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(finish(&mut vm, task, true).as_int(), Some(42));
}
