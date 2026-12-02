use super::*;

#[test]
fn typed_locals_and_captured_bindings_check_dynamic_writes() {
    assert_source_result(
        r#"
        fn dynamic(value: any) -> any { value }

        fn main() -> int {
            let samples = dynamic([1.5]);
            let gain: float = samples[0];
            let mut settings: (table | null) = null;
            if settings != null { throw "optional local was initialized incorrectly"; }
            settings = dynamic({gain: gain});
            if settings?.gain != 1.5 { throw "table assignment lost its value"; }

            let mut initial_score: int = 0;
            initial_score = dynamic(6);
            initial_score += 1;
            if initial_score != 7 { throw "typed scalar assignment lost its value"; }

            let mut score: int = initial_score;
            let mut frames: array = [4];
            let original = frames;
            fn update(value: any) {
                score = value;
                score += 2;
            }
            fn replace(value: any) { frames = value; }
            let replacement = [9];
            update(40);
            replace(replacement);

            let mut rejected = 0;
            try { update("wrong"); } catch error { rejected += 1; }
            try { replace("wrong"); } catch error { rejected += 1; }
            if rejected != 2 || frames != replacement || original[0] != 4 {
                throw "captured assignment broke its type check or array identity";
            }
            score
        }
        "#,
        42,
    );
}

#[test]
fn typed_closure_defaults_accept_typed_function_results() {
    assert_source_result(
        r#"
        fn preferred(show_name: bool) -> (int | string) {
            if show_name { "standard" } else { 17 }
        }
        fn limit() -> int { 9 }

        fn main() -> int {
            let mut show_name = false;
            let read = |value: (int | string) = preferred(show_name)| value;
            if read() != 17 { throw "integer default was lost"; }
            show_name = true;
            if read() != "standard" { throw "string default was lost"; }

            let read_limit = |value: int = limit()| value;
            read_limit()
        }
        "#,
        9,
    );
}
