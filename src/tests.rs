#[cfg(test)]
mod tests {
    #[test]
    fn test_type_inference_passing_cases() {
        let test_cases = [
            ("(+ 1 2)", "Int"),
            ("(and (> 2 1) (= 1 1))", "Bool"),
            ("(do (let id (lambda x x)) (let a (id 10)) (let b (id (= 1 1))) b)", "Bool"),
            ("(do (let id (lambda x x)) (let a (id 10)) (let b (id (= 1 1))) b)", "Bool"),
            ("(do (let xs (vector (vector 1))) (let x (get 0 xs)) (let y (get 0 x)) y)", "Int"),
            ("(do (let xs (vector (vector 1))) (let x (get 0 (get 0 xs))) x)", "Int"),
            ("(lambda x (+ x 1))", "Int -> Int"),
            ("(lambda x (and x (or x x)))", "Bool -> Bool"),
            ("(do (let fn? (lambda a b (and a b))) (fn? (= 1 1) (= 1 2)))", "Bool"),
            ("(do (let process (lambda xs (get 0 xs))) (process (vector 1 2 3 )))", "Int"),
            (
                "(do (let process (lambda xs (do (let x (get 0 xs)) x))) (process (vector (= 1 1))))",
                "Bool",
            ),
            ("(vector 1 2 3)", "[Int]"),
            ("(vector (vector (vector 1)))", "[[[Int]]]"),
            ("nil", "()"),
            ("(do (let x 10) (let fn (lambda (do (let x 2) (* x x)))) (fn))", "Int"),
            (
                "(do (let fn! (lambda b c d a (do (set! (length a) (if d (lambda x (> (+ c b) x)) (lambda _ false)) a) nil))) fn!)",
                "Int -> Int -> Bool -> [Int -> Bool] -> ()",
            ),
            (
                "(do (let Int 0) (let as (lambda _ t t)) (let xs (as (vector) (vector Int))) xs)",
                "[Int]",
            ),
            ("(tuple 0 true)", "{Int Bool}"),
            ("(vector (tuple 0 true) (tuple 1 false))", "[{Int Bool}]"),
            ("(+. 1.23 2.112)", "Dec"),
            ("(tuple (Int->Dec 5) (Dec->Int 5.2))", "{Dec Int}"),
            (
                r#"(do
(let xs (vector (vector (vector))))
(set! (length xs) (vector (vector true)) xs)
(set! (length xs) (vector (vector false)) xs)
xs)"#,
                "[[[Bool]]]",
            ),
            (
                "(do (mut x 0) (mut i 0) (while (< i 3) (do (alter! x (+ x i)) (alter! i (+ i 1)))) x)",
                "Int",
            ),
        ];

        for (inp, out) in &test_cases {
            let exprs = crate::parser::parse(inp).unwrap();

            if let Some(expr) = exprs.first() {
                let result = crate::infer::infer_with_builtins_typed(
                    expr,
                    crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
                )
                .map(|(typ, _)| typ);
                // Assert that the result is Ok
                assert!(
                    result.is_ok(),
                    "Type inference should succeed for expression: {}",
                    inp
                );
                // Optionally, check that the type is Int
                if let Ok(typ) = result {
                    // println!("{:?}", inp);
                    assert_eq!(
                        typ.to_string(),
                        *out,
                        "Type of expression should match expected"
                    );
                }
            } else {
                panic!("No expressions found in parsed result for: {}", inp);
            }
        }
    }

    #[test]
    fn test_type_inference_allows_repeated_discard_params() {
        let exprs = crate::parser::parse("(lambda _ _ 0)").unwrap();
        let expr = exprs.first().expect("lambda should parse");
        let result = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .map(|(typ, _)| typ.to_string());
        assert!(result.is_ok(), "discard params should infer successfully");
        let typ = result.unwrap();
        assert!(
            typ.ends_with("-> Int"),
            "discard-param lambda should still infer as a function, got {}",
            typ
        );
    }

    #[test]
    fn test_enum_variants_have_the_declared_type() {
        let exprs = crate::parser::parse(
            "(do (enum Letter A B C) (let pick (lambda x (match x A 1 B 3 C 4))) (pick B))",
        )
        .unwrap();
        let expr = exprs.first().expect("enum program should parse");
        let (typ, _) = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("enum program should infer");
        assert_eq!(typ.to_string(), "Int");
    }

    #[test]
    fn test_payload_enum_supports_recursive_construction_and_match_bindings() {
        let source = r#"(do
            (enum Tree Empty (Node value Int left Tree right Tree))
            (let tree (Node 4 (Node 2 Empty Empty) (Node 7 Empty Empty)))
            (letrec size
              (lambda (tree)
                (match tree
                  Empty 0
                  (Node value left right) (+ 1 (+ (size left) (size right))))))
            (size tree))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "3");
    }

    #[test]
    fn test_payload_enum_match_requires_correct_binding_arity() {
        let exprs = crate::parser::parse(
            "(do (enum Maybe None (Some value Int)) (match (Some 1) None 0 (Some) 1))",
        )
        .unwrap();
        let err = crate::infer::infer_with_builtins_typed(
            exprs.first().expect("payload enum program should parse"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("wrong match binding arity must fail");
        assert!(err.contains("needs 1 bindings, got 0"), "{err}");
    }

    #[test]
    fn test_payload_enum_equality_compares_tags_for_both_operands() {
        let source = r#"(do
            (enum Choice Zero (A value Int) (B value Int) Other)
            [
              (=~ Zero Zero) (=~ Zero (A 1)) (=~ Zero (B 2)) (=~ Zero Other)
              (=~ (A 1) Zero) (=~ (A 1) (A 1)) (=~ (A 1) (B 2)) (=~ (A 1) Other)
              (=~ (B 2) Zero) (=~ (B 2) (A 1)) (=~ (B 2) (B 2)) (=~ (B 2) Other)
              (=~ Other Zero) (=~ Other (A 1)) (=~ Other (B 2)) (=~ Other Other)
            ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[true false false false false true false false false false true false false false false true]"
        );
    }

    #[test]
    fn test_enum_match_requires_exhaustive_variants() {
        let exprs = crate::parser::parse("(do (enum Letter A B C) (match A A 1 B 2))").unwrap();
        let err = crate::infer::infer_with_builtins_typed(
            exprs.first().expect("enum program should parse"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("incomplete enum match must fail");
        assert!(
            err.contains("non-exhaustive match on Letter: missing C"),
            "{err}"
        );
    }

    #[test]
    fn test_enum_match_rejects_unreachable_default_after_all_variants() {
        let exprs = crate::parser::parse("(do (enum Letter A B) (match A A 1 B 2 _ 3))").unwrap();
        let err = crate::infer::infer_with_builtins_typed(
            exprs.first().expect("enum program should parse"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("wildcard after every enum variant must be unreachable");
        assert!(
            err.contains(
                "unreachable match '_' branch: all variants of Letter are already covered"
            ),
            "{err}"
        );
    }

    #[test]
    fn test_enum_tags_do_not_unify_with_ints() {
        let exprs = crate::parser::parse("(do (enum Letter A B C) (+ A 1))").unwrap();
        let err = crate::infer::infer_with_builtins_typed(
            exprs.first().expect("enum program should parse"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("enum tag must not be accepted as an Int");
        assert!(err.contains("expected Int but got Letter"), "{err}");
    }

    #[test]
    fn test_record_is_nominal_and_supports_typed_construction_and_access() {
        let source = r#"(do
            (record Point x Int y Int)
            (let point (Point 3 4))
            (+ (Point/x point) (Point/y point)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "7");

        let raw_tuple =
            crate::parser::parse("(do (record Point x Int y Int) (Point/x (tuple 3 4)))")
                .expect("record mismatch program should parse");
        let err = crate::infer::infer_with_builtins_typed(
            raw_tuple
                .first()
                .expect("program should have a root expression"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("a raw tuple must not be accepted as a nominal record");
        assert!(err.contains("expected Point but got {Int Int}"), "{err}");
    }

    #[test]
    fn test_wasi_result_renderer_serializes_record_vectors() {
        let source = r#"(do
            (record Point y Int x Int)
            [(Point 0 2) (Point 0 3) (Point 1 2)])"#;
        assert_eq!(
            run_program_output(source),
            "[Point{ y 0 x 2} Point{ y 0 x 3} Point{ y 1 x 2}]"
        );
    }

    #[test]
    fn test_record_and_payload_enum_runtime_use_single_inline_allocation() {
        let expr = crate::parser::build(
            r#"(do
                (record Point x Int label [Char])
                (enum Tree Empty (Node point Point left Tree right Tree))
                (Node (Point 3 "root") Empty Empty))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("record program should compile");

        let record_start = wat
            .find("  (func $record_new_i32")
            .expect("record runtime should be present");
        let enum_start = wat
            .find("  (func $enum_new_i32")
            .expect("payload-enum runtime should be present");
        let vec_start = wat
            .find("  (func $vec_get_i32")
            .expect("vector runtime should follow record runtime");
        let record_runtime = &wat[record_start..enum_start];
        let enum_runtime = &wat[enum_start..vec_start];

        assert_eq!(
            record_runtime.matches("call $alloc").count(),
            1,
            "records should allocate header, fields, and ref bitmap together:\n{record_runtime}"
        );
        assert_eq!(
            enum_runtime.matches("call $alloc").count(),
            1,
            "payload enums should allocate header, fields, and ref bitmap together:\n{enum_runtime}"
        );
        wat::parse_str(&wat).expect("compact record module should encode");
    }

    #[test]
    fn test_parameterized_records_and_enums_infer_independent_instantiations() {
        let source = r#"(do
            (record Pair T K first T second K)
            (enum Result T E (Ok value T) (Err error E))
            (let ints (Some 7))
            (let text (Some "calque"))
            (let pair (Pair ints text))
            (let failure (Err "no"))
            (+ (match (Pair/first pair)
                 None 0
                 (Some value) value)
               (match failure
                 (Ok value) 0
                 (Err error) (length error))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "9");

        let mixed = r#"(do
            (enum Option T None (Some value T))
            [(Some 1) (Some "not-an-int")])"#;
        let expr = crate::parser::build(mixed).expect("generic mismatch program should build");
        let err = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect_err("distinct Option instantiations must not unify");
        assert!(
            err.contains("Vector element 2") && err.contains("Int") && err.contains("[Char]"),
            "unexpected generic mismatch: {err}"
        );
    }

    #[test]
    fn test_parameterized_recursive_enum_and_rigid_signature() {
        let source = r#"(do
            (enum Tree T
              Empty
              (Node value T left (Tree T) right (Tree T)))
            (sig count ((Tree T) -> Int))
            (let count
              (lambda (tree)
                (match tree
                  Empty 0
                  (Node _ _ _) 1)))
            (let tree (Node 8 (Node 3 Empty Empty) Empty))
            (count tree))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "1");

        let expr = crate::parser::build(source).expect("generic tree program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("generic tree program should compile");
        wat::parse_str(&wat).expect("generic tree module should encode");
    }

    #[test]
    fn test_parameterized_adt_helpers_and_serde_are_polymorphic_and_safe() {
        // Constructors and accessors used as values are emitted once per
        // nominal declaration.  Exercise scalar and managed instantiations in
        // the same program so their erased helper ownership map cannot be
        // accidentally specialized to whichever call happens to come first.
        let helpers = r#"(do
            (record Box T value T)
            (let box Box)
            (let unbox Box/value)
            (let some Some)
            (+ (unbox (box 4))
               (+ (length (unbox (box "managed")))
                  (length (match (some "text")
                            None ""
                            (Some value) value)))) )"#;
        assert_std_program_output_matches_with_and_without_optimizer(helpers);
        assert_eq!(run_program_output_with_std_and_opts(helpers, true), "15");

        let serde = r#"(do
            (record Pair T K first T second K)
            (enum Tree T Empty (Node value T left (Tree T) right (Tree T)))
            (let pair-text (serialize (Pair 3 "Calque")))
            (sig pair (Pair Int [Char]))
            (let pair (deserialize pair-text))
            (let tree-text (serialize (Node 4 Empty Empty)))
            (sig tree (Tree Int))
            (let tree (deserialize tree-text))
            (match tree
              Empty 0
              (Node value left right) (+ (Pair/first pair) value)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(serde);
        assert_eq!(run_program_output_with_std_and_opts(serde, true), "7");
    }

    #[test]
    fn test_standard_result_carries_typed_success_or_error() {
        let source = r#"(do
            (let divide
              (lambda numerator denominator
                (if (= denominator 0)
                  (Result/err "division by zero")
                  (Result/ok (/ numerator denominator)))))
            { (match (divide 12 3)
                (Result/ok value) value
                (Result/err error) 0)
              (match (divide 12 0)
                (Result/ok value) 0
                (Result/err error) (length error)) })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 4 16 }"
        );
    }

    #[test]
    fn test_standard_ord_sorts_scalars() {
        let source = r#"(do
            { (sort/ord Ord/Int [3 1 2])
              (sort/ord Ord/Dec [3.2 1.1 2.4]) })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ [1 2 3] [1.1 2.4 3.2] }"
        );
    }

    #[test]
    fn test_lsp_source_fallback_understands_parameterized_enum_headers() {
        let source = r#"(enum Option T None (Some value T))"#;
        assert_eq!(
            crate::lsp_native_core::enum_variant_type_in_source(source, "None"),
            Some("(Option T)".to_string())
        );
        assert_eq!(
            crate::lsp_native_core::enum_variant_type_in_source(source, "Some"),
            Some("T -> (Option T)".to_string())
        );
        assert_eq!(
            crate::lsp_native_core::payload_enum_constructor_signatures_in_source(source),
            vec![("Some".to_string(), "T -> (Option T)".to_string())]
        );
    }

    #[test]
    fn test_record_vectors_preserve_vector_operations() {
        let source = r#"(do
            (record Point x Int y Int)
            (let points [])
            (capacity! 4 points)
            (push! (Point 1 2) points)
            (push! (Point 3 4) points)
            (set! 0 (Point 5 6) points)
            (let point (get 0 points))
            {(Point/x point) (Point/y point) (length points)})"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 5 { 6 2 } }"
        );

        let expr = crate::parser::build(source).expect("record-vector program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("record-vector program should compile");
        assert!(
            !wat.contains("$vec_new_packed_record_i32"),
            "record vectors must use ordinary pointer storage:\n{wat}"
        );
        assert!(
            wat.contains("call $record_new_i32"),
            "record values stored in vectors must be ordinary record pointers:\n{wat}"
        );
        wat::parse_str(&wat).expect("packed-record module should encode");
    }

    #[test]
    fn test_record_vector_builder_uses_ordinary_pointer_storage() {
        let source = r#"(do
            (record Point x Int y Int)
            (let points (Vector/new (lambda (i) (Point i (+ i 1))) 2))
            (let point (get 1 points))
            {(Point/x point) (Point/y point)})"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 1 2 }"
        );

        let wat = compile_std_program_to_wat(source, true);
        assert!(
            !wat.contains("1447380021") && wat.contains("call $vec_get_i32"),
            "record-vector access must use ordinary pointer storage:\n{wat}"
        );
        wat::parse_str(&wat).expect("generic record-vector module should encode");
    }

    #[test]
    fn test_packed_record_vector_runtime_is_omitted() {
        let plain_source = r#"(do
            (let xs [])
            (push! 1 xs)
            (get 0 xs))"#;
        let plain_wat = compile_std_program_to_wat(plain_source, true);
        assert!(
            !plain_wat.contains("$vec_new_packed_record_i32") && !plain_wat.contains("1447380021"),
            "ordinary programs should not carry the packed record-vector runtime:\n{plain_wat}"
        );
        wat::parse_str(&plain_wat).expect("ordinary vector module should encode");

        let record_vector = r#"(do
            (record Point x Int y Int)
            (let points [(Point 3 4)])
            (let point (get 0 points))
            (+ (Point/x point) (Point/y point)))"#;
        let record_wat = compile_std_program_to_wat(record_vector, true);
        assert!(
            !record_wat.contains("$vec_new_packed_record_i32"),
            "record vectors must not enable packed storage:\n{record_wat}"
        );
        wat::parse_str(&record_wat).expect("record-only module should encode");
    }

    #[test]
    fn test_optimized_scalar_record_projections_elide_the_record_allocation() {
        let source = r#"(do
            (record Point x Int y Int)
            (let sum-point
              (lambda (x y)
                (let point (Point x y))
                (+ (Point/x point) (Point/y point))))
            (sum-point 3 4))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "7");

        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("optimized record projection program should compile");
        assert_eq!(
            wat.matches("call $record_new_i32").count(),
            0,
            "a scalar record used only by its accessors should stay in locals:\n{wat}"
        );
        wat::parse_str(&wat).expect("scalar-replaced record module should encode");
    }

    #[test]
    fn test_scalar_record_replacement_preserves_field_effect_order_and_keeps_managed_records() {
        let scalar_source = r#"(do
            (record Point x Int y Int)
            (let seen [])
            (let mark (lambda (n) (push! n seen) n))
            (let point (Point (mark 3) (mark 4)))
            {(Point/x point) seen})"#;
        assert_std_program_output_matches_with_and_without_optimizer(scalar_source);
        assert_eq!(
            run_program_output_with_std_and_opts(scalar_source, true),
            "{ 3 [3 4] }"
        );

        let scalar_expr = crate::parser::build(scalar_source).expect("program should build");
        let scalar_wat = crate::wat::compile_program_to_wat_with_opts(&scalar_expr, true)
            .expect("optimized scalar record program should compile");
        assert!(
            scalar_wat.contains("call $record_new_i32"),
            "effectful scalar fields must retain their source evaluation order:\n{scalar_wat}"
        );

        let managed_source = r#"(do
            (record Label text [Char])
            (let label (Label "calque"))
            (Label/text label))"#;
        assert_std_program_output_matches_with_and_without_optimizer(managed_source);
        let managed_expr = crate::parser::build(managed_source).expect("program should build");
        let managed_wat = crate::wat::compile_program_to_wat_with_opts(&managed_expr, true)
            .expect("managed record program should compile");
        assert!(
            managed_wat.contains("call $record_new_i32"),
            "managed fields must retain normal record ownership semantics:\n{managed_wat}"
        );

        let trapping_source = r#"(do
            (record Point x Int y Int)
            (let xs [1])
            (let point (Point 1 (get 4 xs)))
            (Point/x point))"#;
        let trapping_expr = crate::parser::build(trapping_source).expect("program should build");
        let trapping_wat = crate::wat::compile_program_to_wat_with_opts(&trapping_expr, true)
            .expect("trapping record program should compile");
        assert!(
            trapping_wat.contains("call $record_new_i32"),
            "a potentially trapping field must not be discarded:\n{trapping_wat}"
        );
    }

    #[test]
    fn test_optimized_immediate_scalar_payload_match_elides_enum_allocation() {
        let source = r#"(do
            (enum Choice Other (Pair left Int right Int))
            (let seen [])
            (let mark (lambda (n) (push! n seen) n))
            (match (Pair (mark 3) (mark 4))
              Other {0 seen}
              (Pair left right) {(+ left right) seen}))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 7 [3 4] }"
        );

        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("optimized immediate match should compile");
        assert_eq!(
            wat.matches("call $enum_new_i32").count(),
            0,
            "a scalar payload enum matched immediately should stay in locals:\n{wat}"
        );

        let managed_source = r#"(do
            (enum Message Empty (Text contents [Char]))
            (match (Text "hello")
              Empty 0
              (Text contents) (length contents)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(managed_source);
        let managed_expr = crate::parser::build(managed_source).expect("program should build");
        let managed_wat = crate::wat::compile_program_to_wat_with_opts(&managed_expr, true)
            .expect("managed immediate match should compile");
        assert!(
            managed_wat.contains("call $enum_new_i32"),
            "managed enum payloads must retain normal ownership semantics:\n{managed_wat}"
        );
    }

    #[test]
    fn test_record_cannot_shadow_a_builtin_type_name() {
        let exprs = crate::parser::parse("(record Int value Int)").expect("record should parse");
        let err = crate::infer::infer_with_builtins_typed(
            exprs
                .first()
                .expect("program should have a root expression"),
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("record must not shadow Int");
        assert!(
            err.contains("record 'Int' conflicts with the built-in type name"),
            "{err}"
        );
    }

    #[test]
    fn test_record_constructor_and_accessor_work_in_lambdas_and_vectors() {
        let source = r#"(do
            (record Node hash Int value Int left Int right Int)
            (let make (lambda (x) (Node x (+ x 1) -1 -1)))
            (let nodes [(make 3) (make 8)])
            (let node (get 1 nodes))
            (+ (Node/hash node) (Node/value node)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "17");
    }

    #[test]
    fn test_record_constructor_and_accessor_are_first_class_and_curried() {
        let source = r#"(do
            (record Point x Int y Int)
            (record Factory make (Int -> Int -> Point))
            (let make Point)
            (let get-x Point/x)
            (let make-x (make 4))
            (let makers [Point])
            (let accessors [get-x])
            (let factory (Factory Point))
            (+ ((get 0 accessors) (make-x 9))
               (Point/y ((get 0 makers) 3 8))
               (Point/x ((Factory/make factory) 2 7))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "14");
    }

    #[test]
    fn test_record_destructuring_uses_declared_field_accessors() {
        let source = r#"(do
            (record Point x Int y Int)
            (let point (Point 3 4))
            (let (Point x y) point)
            (+ x y))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "7");
    }

    #[test]
    fn test_record_destructuring_can_alias_fields_that_collide_with_globals() {
        let source = r#"(do
            (record Pair first Int second Int)
            (let pair (Pair 3 4))
            (let (Pair (first left) (second right)) pair)
            (+ left right))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "7");
    }

    #[test]
    fn test_record_destructuring_plain_field_can_shadow_tree_shaken_std_name() {
        let source = r#"(do
            (record SignedFlag negative? Bool digits [Int])
            (let value (SignedFlag true [1 2]))
            (let (SignedFlag negative? digits) value)
            {negative? digits})"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ true [1 2] }"
        );
    }

    #[test]
    fn test_record_owns_mixed_scalar_and_managed_fields() {
        let source = r#"(do
            (record Message title [Char] tags [[Char]] count Int)
            (let title "calque")
            (let message (Message title ["typed" "lisp"] 2))
            (+ (length (Message/title message))
               (length (get 0 (Message/tags message)))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "11");
    }

    #[test]
    fn test_record_managed_field_accessor_survives_temporary_owner_cleanup() {
        let source = r#"(do
            (record Label text [Char])
            (let labels [(Label "first") (Label "second")])
            (Label/text (get 1 labels)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "second");
    }

    #[test]
    fn test_wat_managed_record_wrapper_summaries_avoid_caller_retain_churn() {
        let source = r#"(do
            (record Label text [Char])
            (let make-label (lambda (text) (Label text)))
            (let text-of (lambda (label) (Label/text label)))
            (let label (make-label "hello"))
            (let text (text-of label))
            (length text))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "5");

        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main = &wat[main_start..];
        assert!(
            !main.contains("call $rc_retain_vec"),
            "calls returning a fresh record or owned record field should transfer ownership to the destination local:\n{main}"
        );

        let enum_source = r#"(do
            (enum Message Empty (Text contents [Char]))
            (let make-text (lambda (contents) (Text contents)))
            (let message (make-text "hello"))
            (match message
              Empty 0
              (Text contents) (length contents)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(enum_source);
        let enum_expr = crate::parser::build(enum_source).expect("program should build");
        let enum_wat = crate::wat::compile_program_to_wat_with_opts(&enum_expr, false)
            .expect("program should compile");
        let enum_main_start = enum_wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let enum_main = &enum_wat[enum_main_start..];
        assert!(
            !enum_main.contains("call $rc_retain_vec"),
            "a wrapper returning a fresh payload enum should transfer ownership to its destination local:\n{enum_main}"
        );
    }

    #[test]
    fn test_record_can_own_function_field() {
        let source = r#"(do
            (record Callback run (Int -> Int))
            (let callback (Callback (lambda (x) (+ x 1))))
            ((Callback/run callback) 4))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "5");
    }

    #[test]
    fn test_record_closure_field_cannot_form_a_managed_cycle() {
        let program = r#"(do
            (record Holder callback (Int -> Int))
            (let xs [])
            (let callback (lambda (n) (length xs)))
            (push! (Holder callback) xs)
            0)"#;
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let err = crate::wat::compile_program_to_wat(&wrapped)
            .expect_err("record-mediated RC cycle should fail at compile time");
        assert!(
            err.contains("compile-time RC cycle check") && err.contains("push!"),
            "expected record-mediated RC cycle error, got: {}",
            err
        );
    }

    #[test]
    fn test_record_names_are_available_in_signatures() {
        let source = r#"(do
            (record Point x Int y Int)
            (sig shift (Point -> Point))
            (let shift (lambda (point) (Point (+ (Point/x point) 1) (Point/y point))))
            (shift (Point 4 9)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "Point{ x 5 y 9}"
        );
    }

    #[test]
    fn test_record_serialization_round_trip() {
        let source = r#"(do
            (record Point x Int y Int)
            (let saved (serialize (Point 3 4)))
            (sig restored Point)
            (let restored (deserialize saved))
            (+ (Point/x restored) (Point/y restored)))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "7");
    }

    #[test]
    fn test_recursive_payload_enum_serialization_round_trip() {
        let source = r#"(do
            (enum Tree Empty (Node value Int left Tree right Tree))
            (let saved (serialize (Node 4 (Node 2 Empty Empty) Empty)))
            (sig restored Tree)
            (let restored (deserialize saved))
            (match restored
              Empty 0
              (Node value left right)
                (match left
                  Empty 0
                  (Node left-value left-left left-right) (+ value left-value))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "6");
    }

    #[test]
    fn test_wasi_deserialize_rejects_missing_payload_enum_fields() {
        let source = r#"(do
            (enum Tree Empty (Node value Int left Tree right Tree))
            (sig tree Tree)
            (let tree (deserialize "Tree{ Node 4 Tree{ Empty } }"))
            tree)"#;
        let error = run_program_error_with_debug_guards(source);
        assert!(
            !error.is_empty(),
            "a payload enum with missing fields must trap rather than invent a value"
        );
    }

    #[test]
    fn test_record_managed_field_serialization_round_trip() {
        let source = r#"(do
            (record Person name [Char] tags [[Char]])
            (let saved (serialize (Person "Ada" ["math" "logic"])))
            (sig restored Person)
            (let restored (deserialize saved))
            (+ (length (Person/name restored))
               (length (get 1 (Person/tags restored)))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "8");
    }

    #[test]
    fn test_wasi_deserialize_rejects_missing_record_integer_fields() {
        let source = r#"(do
            (record Point x Int y Int)
            (sig point Point)
            (let point (deserialize "Point{ x  y }"))
            (Point/x point))"#;
        let error = run_program_error_with_debug_guards(source);
        assert!(
            !error.is_empty(),
            "missing integer field must trap rather than deserialize as zero"
        );
    }

    #[test]
    fn test_wasi_deserialize_rejects_an_empty_decimal() {
        let source = r#"(do
            (sig value Dec)
            (let value (deserialize ""))
            value)"#;
        let error = run_program_error_with_debug_guards(source);
        assert!(
            !error.is_empty(),
            "an empty decimal must trap rather than deserialize as zero"
        );
    }

    #[test]
    fn test_enum_match_runtime_and_optimizer_agree() {
        let source = r#"(do
            (enum Letter A B C)
            (sig score (Letter -> Int))
            (let score (lambda letter (match letter A 1 B 3 C 4)))
            [ (score A) (score B) (score C) ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[1 3 4]"
        );
    }

    #[test]
    fn test_wat_lambda_uses_enum_variants_as_constants_not_closure_captures() {
        let source = r#"(do
            (enum Direction Up Down)
            (let input "()())")
            (let directions
              (map
                (lambda (c)
                  (if (=# c '(') Up Down))
                input))
            (map (lambda (direction)
              (match direction Up 1 Down 0)) directions))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[1 0 1 0 0]"
        );
    }

    #[test]
    fn test_match_accepts_a_top_level_enum_typed_variable() {
        let source = r#"(do
            (enum Letter A B C)
            (let letter B)
            (match letter
              A "first"
              B "second"
              C "third"))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "second");
    }

    #[test]
    fn test_enum_equality_requires_the_same_enum_and_compiles_to_scalar_equality() {
        let source = r#"(do
            (enum Shape Rock Paper Scissors)
            [ (=~ Rock Rock) (=~ Rock Paper) ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[true false]"
        );

        let inferred_operands = r#"(do
            (enum Shape Rock Paper Scissors)
            (enum Outcome Lose Draw Win)
            (let outcome (lambda ({ left right })
              (cond
                (=~ left right) Draw
                (and (=~ left Rock) (=~ right Paper)) Win
                Lose)))
            (match (outcome { Rock Paper })
              Lose "lose"
              Draw "draw"
              Win "win"))"#;
        assert_std_program_output_matches_with_and_without_optimizer(inferred_operands);
        assert_eq!(
            run_program_output_with_std_and_opts(inferred_operands, true),
            "win"
        );

        let cross_enum = crate::parser::build(
            r#"(do
                (enum Shape Rock Paper)
                (enum Outcome Lose Win)
                (=~ Rock Lose))"#,
        )
        .expect("program should build");
        let err = crate::infer::infer_with_builtins_typed(
            &cross_enum,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("different enum types must not compare");
        assert!(err.contains("Cannot unify Shape with Outcome"), "{err}");

        let int_operand = crate::parser::build(r#"(do (enum Shape Rock Paper) (=~ Rock 1))"#)
            .expect("program should build");
        let err = crate::infer::infer_with_builtins_typed(
            &int_operand,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("enum and Int must not compare");
        assert!(err.contains("Cannot unify Shape with Int"), "{err}");
    }

    #[test]
    fn test_table_accepts_enum_keys_without_string_conversion() {
        let source = r#"(do
            (enum Letter A B C)
            (sig points [[{ Letter Int }]])
            (let points (Table/new))
            (Table/set! A 1 points)
            (Table/set! B 3 points)
            (snd (get 0 (Table/get A points))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "1");
    }

    #[test]
    fn test_table_scalar_key_does_not_alias_a_wasm_heap_address() {
        // `65544` is large enough to overlap a live Wasm heap address in a
        // small program. Table helpers must retain the concrete `Int` key
        // type through their library call chain rather than guessing from the
        // raw i32 bit pattern whether this is a vector pointer.
        let source = r#"(do
            (let table (Table/new))
            (Table/set! 65544 1 table)
            (Table/get* 65544 table))"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "Option{ Some 1 }"
        );
    }

    #[test]
    fn test_table_keep_preserves_values_not_keys() {
        let source = r#"(do
            (let table (Table/new))
            (Table/set! 10 101 table)
            (Table/set! 20 202 table)
            (let kept (Table/keep [10] table))
            (Table/get* 10 kept))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "Option{ Some 101 }"
        );
    }

    #[test]
    fn test_table_uses_structural_payload_enum_keys() {
        let source = r#"(do
            (enum Tree Empty (Node value Int left Tree right Tree))
            (let table (Table/new))
            (Table/set! (Node 1 (Node 2 Empty Empty) Empty) 7 table)
            {
              (Table/has? (Node 1 (Node 2 Empty Empty) Empty) table)
              (Table/has? (Node 1 (Node 3 Empty Empty) Empty) table)
              (snd (get 0 (Table/get (Node 1 (Node 2 Empty Empty) Empty) table)))
            })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ true { false 7 } }"
        );
    }

    #[test]
    fn test_table_payload_enum_keys_recurse_through_nested_vectors() {
        let source = r#"(do
            (enum Label End (Named words [[Char]]))
            (let table (Table/new))
            (Table/set! (Named ["calque" "lisp"]) 7 table)
            {
              (Table/has? (Named ["calque" "lisp"]) table)
              (Table/has? (Named ["calque" "rust"]) table)
              (snd (get 0 (Table/get (Named ["calque" "lisp"]) table)))
            })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ true { false 7 } }"
        );
    }

    #[test]
    fn test_table_payload_enum_keys_recurse_through_records_and_tuples() {
        let source = r#"(do
            (record Point x Int label [Char])
            (enum Marker End (At point Point pair { [Char] Int }))
            (let table (Table/new))
            (Table/set! (At (Point 3 "north") {"origin" 9}) 42 table)
            {
              (Table/has? (At (Point 3 "north") {"origin" 9}) table)
              (Table/has? (At (Point 4 "north") {"origin" 9}) table)
              (Table/has? (At (Point 3 "south") {"origin" 9}) table)
              (Table/has? (At (Point 3 "north") {"other" 9}) table)
              (snd (get 0 (Table/get (At (Point 3 "north") {"origin" 9}) table)))
            })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ true { false { false { false 42 } } } }"
        );
    }

    #[test]
    fn test_table_accepts_structural_tuple_and_record_keys() {
        let source = r#"(do
            (record Point x Int label [Char])
            (let points (Table/new))
            (Table/set! (Point 3 "north") 9 points)
            (let origins (Table/new))
            (Table/set! {"origin" 0} 4 origins)
            {
              (snd (get 0 (Table/get (Point 3 "north") points)))
              (snd (get 0 (Table/get {"origin" 0} origins)))
            })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 9 4 }"
        );
    }

    #[test]
    fn test_wasi_serializes_enum_table_entries_by_variant_name() {
        let source = r#"(do
            (enum Letter A B C)
            (sig points [[{ Letter Int }]])
            (let points (Table/new))
            (Table/set! A 1 points)
            (Table/set! B 3 points)
            (Table/get A points))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[{ A 1 }]"
        );
    }

    #[test]
    fn test_wasi_deserializes_enum_table_keys_by_variant_name() {
        let source = r#"(do
            (enum Shape Rock Paper Scissors)
            (sig table [[{ Shape Int }]])
            (let table (Table/new))
            (Table/set! Rock 1 table)
            (Table/set! Scissors 2 table)
            (let encoded (serialize table))
            (sig restored [[{ Shape Int }]])
            (let restored (deserialize encoded))
            (snd (get 0 (Table/get Rock restored))))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "1");

        // Shared prefixes exercise the generated enum-name trie rather than
        // only the easy one-letter-distinct case.
        let shared_prefixes = r#"(do
            (enum HttpCode NotFound NotAllowed Success)
            (sig code HttpCode)
            (let code (deserialize "NotAllowed"))
            (match code NotFound 1 NotAllowed 2 Success 3))"#;
        assert_std_program_output_matches_with_and_without_optimizer(shared_prefixes);
        assert_eq!(
            run_program_output_with_std_and_opts(shared_prefixes, true),
            "2"
        );
    }

    #[test]
    fn test_table_enum_key_rejects_a_string_key() {
        let source = r#"(do
            (enum Letter A B C)
            (sig points [[{ Letter Int }]])
            (let points (Table/new))
            (Table/set! A 1 points)
            (Table/set! "A" 2 points))"#;
        let std_ast = crate::baked::load_ast();
        let crate::parser::Expression::Apply(items) = std_ast else {
            panic!("standard library should be a do expression");
        };
        let expr = crate::parser::merge_std_and_program(source, items[1..].to_vec())
            .expect("enum table program should merge with the standard library");
        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("string must not be accepted as a Letter table key");
        assert!(err.contains("expected [Char] but got Letter"), "{err}");
    }

    #[test]
    fn test_type_inference_single_arg_variadic_desugar_produces_callable() {
        let exprs = crate::parser::parse("(or false)").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let result = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .map(|(typ, _)| typ.to_string());
        assert!(result.is_ok(), "single-arg or should infer successfully");
        assert_eq!(result.unwrap(), "Bool -> Bool");
    }

    #[test]
    fn test_type_inference_failure() {
        // Test cases that should result in type inference errors
        let test_cases = [
            ("(+ 1 (= 1 1))", r#"Arithmetic operator '+' expected Int but got Bool
(+ 1 (= 1 1))"#),
            ("(1 2)", "Cannot apply non-function type: Int\n(1 2)"),
            ("(do (let t 10) (t))", "Cannot apply non-function type: Int\n(t)"),
            (
                "(do (let f (lambda x (vector x))) (let [a] (f)) a)",
                "Function 'f' expects at least 1 argument but got 0; use the bare name 'f' for the function value\n(f)",
            ),
            ("(let x (vector 1 2 (= 1 2)))", "Vector element 3 expected Int but got Bool\n(vector 1 2 (= 1 2))"),
            ("(vector 1 2 (> 1 2))", "Vector element 3 expected Int but got Bool\n(vector 1 2 (> 1 2))"),
            ("(lambda x (and x 42))", "Logical operator 'and' expected Bool but got Int\n(and x 42)"),
            ("(summation (range 1 10))", "Undefined variable: summation"),
            ("(if 1 10 20)", r#"if condition expected Bool but got Int
(if 1 10 20)"#),
            (
                "(if (= 1 2) 10 (= 0 1))",
                r#"if branches must match: then branch is Int but else branch is Bool
(if (= 1 2) 10 (= 0 1))"#,
            ),
            ("(do (let x 10) (let x 2))", "Variable 'x' already defined in this scope"),
            (
                "(vector (tuple 0 true) (tuple true 0))",
                "Tuple field 1 expected Int but got Bool\n(tuple 0 true) (tuple true 0)",
            ),
            ("(+ 1.23 2)", "Arithmetic operator '+' expected Int but got Dec\n(+ 1.23 2)"),
            (
                r#"(do (let xs (vector (vector (vector))))
(set! (length xs) (vector (vector true)) xs)
(set! (length xs) (vector (vector 1)) xs))"#,
                "set! value expected Bool but got Int\n(set! (length xs) (vector (vector 1)) xs)",
            ),
            (
                r#"(do
(let xs (vector))
(set! (length xs) false xs)
(set! (length xs) 1 xs))"#,
                "set! value expected Bool but got Int\n(set! (length xs) 1 xs)",
            ),
            (
                "(do (mut x 1) (let f (lambda y x)) (f 0))",
                "mut variable 'x' cannot be captured by lambda; use &mut cells for closure-shared mutation",
            ),
            (
                "(do (mut x 1) (let f (lambda y (alter! x y))) (f 0))",
                "mut variable 'x' cannot be captured by lambda; use &mut cells for closure-shared mutation",
            ),
        ];

        for (idx, (inp, out)) in test_cases.iter().enumerate() {
            eprintln!("test_correctness case {}", idx);
            let exprs = crate::parser::parse(inp).unwrap();

            if let Some(expr) = exprs.first() {
                // Check that type inference returns an Err
                let result = crate::infer::infer_with_builtins_typed(
                    expr,
                    crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
                )
                .map(|(typ, _)| typ);
                // Assert that the result is an Err

                assert!(
                    result.is_err(),
                    "Expected type inference error for expression: {}",
                    inp
                );

                // Optionally, you can check the error message
                if let Err(error_msg) = result {
                    assert_eq!(
                        error_msg.to_string(),
                        *out,
                        "Type error should match expected"
                    );
                }
            } else {
                panic!("No expressions found in parsed result");
            }
        }
    }

    #[test]
    fn test_type_inference_call_argument_mismatch_reports_argument_index_and_name() {
        let exprs =
            crate::parser::parse(r#"(do (let add (lambda a b (+ a b))) (add 1 false))"#).unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected call argument mismatch");

        assert!(
            err.contains("Argument 2 of add expected Int but got Bool"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_enum_match_default_and_renamed_string_match_macro() {
        let source = r#"(do
            (enum Letter A B C)
            [ (match B A 1 _ 9)
              (match/string "ok" "no" 1 "ok" 2 0) ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "[9 2]");
    }

    #[test]
    fn test_type_inference_tuple_vector_mismatch_uses_shape_wording() {
        let exprs = crate::parser::parse("(get 0 (tuple 1 2))").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected tuple/vector mismatch");

        assert!(err.contains("Expected vector ["));
        assert!(
            err.contains("got tuple {Int Int}"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_type_inference_get_index_mismatch_reports_index_message() {
        let exprs = crate::parser::parse("(get false (vector 1 2))").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected get index mismatch");

        assert!(
            err.contains("get index expected Int but got Bool"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_type_inference_set_value_mismatch_reports_value_message() {
        let exprs = crate::parser::parse("(do (let xs (vector false)) (set! 0 1 xs))").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected set! value mismatch");

        assert!(
            err.contains("set! value expected Bool but got Int"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_type_inference_vector_element_mismatch_reports_element_index() {
        let exprs = crate::parser::parse("(vector 1 true 3)").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected vector element mismatch");

        assert!(
            err.contains("Vector element 2 expected Int but got Bool"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_type_inference_tuple_field_mismatch_reports_field_index() {
        let exprs = crate::parser::parse("(vector (tuple 1 2) (tuple 1 false))").unwrap();
        let expr = exprs.first().expect("expression should parse");
        let err = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("expected tuple field mismatch");

        assert!(
            err.contains("Tuple field 2 expected Int but got Bool"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_merge_std_allows_std_name_shadowing() {
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program("(let map 10)\nmap", items[1..].to_vec())
            }
            _ => panic!("std ast should be (do ...)"),
        };
        assert!(wrapped.is_ok(), "std name shadowing should be allowed");
    }

    #[test]
    fn test_merge_std_allows_library_helper_name_as_lambda_param() {
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => crate::parser::merge_std_and_program(
                "(let lower (lambda char char))\nlower",
                items[1..].to_vec(),
            ),
            _ => panic!("std ast should be (do ...)"),
        };
        assert!(
            wrapped.is_ok(),
            "library helper names should be allowed as local binders"
        );
    }

    #[test]
    fn test_baked_ast_to_definitions_flattens_nested_top_level_do() {
        let ast = crate::parser::build(
            "(do (do (let inc (lambda x (+ x 1))) (let dec (lambda x (- x 1)))))",
        )
        .expect("nested do should parse");
        let defs = crate::baked::ast_to_definitions(ast, "test")
            .expect("nested top-level do should be flattened");
        assert_eq!(defs.len(), 2);
    }

    #[test]
    fn test_parser_reports_structured_unexpected_closer_for_offbalance_delimiters() {
        let err = crate::parser::build("(do (let x 1)))").expect_err("should fail delimiter check");
        assert!(
            err.contains("parse.delimiter_error: unexpected_closer"),
            "missing error kind, got:\n{}",
            err
        );
        assert!(
            err.contains("parse.found: ')' at"),
            "missing found location, got:\n{}",
            err
        );
        assert!(
            err.contains("parse.fix_hint[0]:"),
            "missing repair hint, got:\n{}",
            err
        );
        assert!(
            err.contains("parse.line_balance["),
            "missing line balance window, got:\n{}",
            err
        );
    }

    #[test]
    fn test_parser_reports_structured_unclosed_opener_at_eof() {
        let err = crate::parser::build("(do (let x 1)").expect_err("should fail delimiter check");
        assert!(
            err.contains("parse.delimiter_error: unclosed_opener"),
            "missing error kind, got:\n{}",
            err
        );
        assert!(
            err.contains("parse.expected_before_eof: ')'"),
            "missing eof expectation, got:\n{}",
            err
        );
        assert!(
            err.contains("parse.open_stack[0]:"),
            "missing open stack, got:\n{}",
            err
        );
    }

    #[test]
    fn test_parser_normalizes_nested_application_syntax() {
        let expr =
            crate::parser::build("((make-adder 2) 3)").expect("nested application should parse");
        assert_eq!(expr.to_lisp(), "(do ((make-adder 2) 3))");
    }

    #[test]
    fn test_baked_apply_macro_matches_direct_application() {
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program("(apply (make-adder 2) 3)", defs)
            .expect("apply macro should expand");
        assert_eq!(expr.to_lisp(), "(do ((make-adder 2) 3))");
    }

    #[test]
    fn test_baked_comp_macro_is_hygienic_and_preserves_stage_order() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let __macro_0 1000)
                (let transform (comp (+ 1) (* 2)))
                (transform 20))"#,
            true,
        );
        assert_eq!(output, "42");
    }

    #[test]
    fn test_baked_pipeline_macros_preserve_data_position_and_lambda_stage_rules() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let inc (lambda n (+ n 1)))
                [
                  (|> 10 (+ 1))
                  (|> 3 (lambda n (+ n 4)))
                  (|> "hello" (comp (map Char->Int) (map/adjacent -) (map abs) sum))
                  (<| 10 (- 20))
                  (<| 3 inc)
                ])"#,
            true,
        );
        assert_eq!(output, "[11 7 13 -10 4]");
    }

    #[test]
    fn test_parser_expands_top_level_letmacro_before_desugar() {
        let expr = crate::parser::build(
            "(do
                    (letmacro unless (lambda cond body (qq (if (not (uq cond)) (uq body) nil))))
                    (unless false (+ 1 2)))",
        )
        .expect("letmacro program should build");
        let built = expr.to_lisp();
        assert!(
            !built.contains("letmacro"),
            "macro definitions should be compile-time only, got: {}",
            built
        );
        assert!(
            !built.contains("(unless "),
            "macro call should be expanded away before desugar, got: {}",
            built
        );
        assert!(
            built.contains("(if (not false) (+ 1 2) nil)"),
            "unless macro should expand into if/not form, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_letmacro_supports_grouped_lambda_params() {
        let built = crate::parser::build(
            r#"(letmacro pair (lambda (a b) (qq {(uq a) (uq b)})))
               (pair 1 2)"#,
        )
        .expect("grouped macro lambda parameters should build");
        assert!(
            built.to_lisp().contains("(tuple 1 2)"),
            "expected grouped macro lambda to expand, got: {}",
            built.to_lisp()
        );
    }

    #[test]
    fn test_parser_letmacro_grouped_lambda_params_support_rest_and_multiple_body_forms() {
        let built = crate::parser::build(
            r#"(letmacro values
                 (lambda (first . rest)
                   (let ignored first)
                   (qq [(uq ignored) (uqs rest)])))
               (values 1 2 3)"#,
        )
        .expect("grouped variadic macro lambda with implicit compile-time do should build");
        let lisp = built.to_lisp();
        assert!(
            lisp.contains("(vector 1 2 3)"),
            "expected grouped variadic macro lambda to expand, got: {}",
            lisp
        );
    }

    #[test]
    fn test_parser_macroexpand_and_macroexpand_1_render_expanded_source() {
        let expr = crate::parser::build(
            "(do
                    (letmacro unless (lambda cond body (qq (if (not (uq cond)) (uq body) nil))))
                    (letmacro when-not (lambda cond body (qq (unless (uq cond) (uq body)))))
                    [(macroexpand-1 (when-not false (+ 1 2)))
                     (macroexpand (when-not false (+ 1 2)))])",
        )
        .expect("macroexpand forms should build");
        let built = expr.to_lisp();
        assert!(
            built.contains("(string 40 117 110 108 101 115 115"),
            "macroexpand-1 should render one-step expansion as a string literal, got: {}",
            built
        );
        assert!(
            built.contains("(string 40 105 102 32 40 110 111 116"),
            "macroexpand should render full expansion as a string literal, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_variadic_letmacro_supports_rest_param_and_splice() {
        let expr = crate::parser::build(
            "(do
                    (letmacro when (lambda cond . body (qq (if (uq cond) (do (uqs body)) nil))))
                    (when true (+ 1 2) (+ 3 4) nil))",
        )
        .expect("variadic letmacro should build");
        let built = expr.to_lisp();
        assert!(
            built.contains("(if true (do (+ 1 2) (+ 3 4) nil) nil)"),
            "variadic macro should splice rest body into do, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_multiclause_letmacro_dispatches_by_arity() {
        let expr = crate::parser::build(
            "(do
                    (letmacro unless
                      ((cond) (qq (if (uq cond) nil nil)))
                      ((cond body) (qq (if (uq cond) nil (uq body))))
                      ((cond then else) (qq (if (uq cond) (uq else) (uq then)))))
                    [(unless false)
                     (unless false (+ 1 2))
                     (unless false (+ 1 2) 9)])",
        )
        .expect("multi-clause letmacro should build");
        let built = expr.to_lisp();
        assert!(
            built.contains("(if false nil nil)"),
            "one-arg clause should expand correctly, got: {}",
            built
        );
        assert!(
            built.contains("(if false nil (+ 1 2))"),
            "two-arg clause should expand correctly, got: {}",
            built
        );
        assert!(
            built.contains("(if false 9 (+ 1 2))"),
            "three-arg clause should expand correctly, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_macro_compile_time_if_arithmetic_and_nested_macro_splice() {
        let expr = crate::parser::build(
            r#"(do
                    (letmacro vec/default/items
                      (lambda n x
                        (if (= n 0)
                            (quote ())
                            (qq ((uq x) (uqs (vec/default/items (- n 1) x)))))))
                    (letmacro vec/default
                      (lambda n x
                        (qq [(uqs (vec/default/items n x))])))
                    (vec/default 5 0))"#,
        )
        .expect("recursive compile-time macro should build");
        assert_eq!(expr.to_lisp(), "(do (vector 0 0 0 0 0))");
    }

    #[test]
    fn test_runtime_static_helper_macros_expand_and_run() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let out [])
                (repeat/static 3
                  (push! 7 out))
                (let unrolled [])
                (unroll/static 4 i
                  (push! i unrolled))
                [
                  (= (length (zeros/static 3)) 3)
                  (= (sum (zeros/static 3)) 0)
                  (= (sum (ones/static 2)) 2)
                  (every? identity (truths/static 2))
                  (every? not (falses/static 2))
                  (=# (get 1 (chars/static 3 'x')) 'x')
                  (= (sum (range/static 2 5)) 14)
                  (= (sum out) 21)
                  (= (sum unrolled) 6)
                ])"#,
            true,
        );
        assert_eq!(
            output.trim(),
            "[true true true true true true true true true]"
        );
    }

    #[test]
    fn test_parser_assert_static_fails_at_macro_expansion() {
        let err = crate::parser::build(
            r#"(do
                (letmacro assert/static
                  (lambda condition
                    (if condition
                        (qq nil)
                        (error "assert/static failed"))))
                (assert/static (= 1 2)))"#,
        )
        .expect_err("false static assertion should fail during macro expansion");
        assert!(
            err.contains("assert/static failed"),
            "expected assert/static failure, got: {}",
            err
        );
    }

    #[test]
    fn test_parser_vector_destructure_uses_explicit_dot_rest() {
        let expr = crate::parser::build("(lambda [a b . rest] [a b rest])")
            .expect("explicit vector rest pattern should build");
        let built = expr.to_lisp();
        assert!(
            built.contains("(let rest (cdr"),
            "vector rest should lower through cdr binding, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_vector_destructure_without_dot_no_longer_captures_implicit_rest() {
        let expr = crate::parser::build("(lambda [a b c] [a b c])")
            .expect("fixed-width vector pattern should build");
        let built = expr.to_lisp();
        assert!(
            !built.contains("(let c (cdr"),
            "last vector binding should not capture implicit rest anymore, got: {}",
            built
        );
    }

    #[test]
    fn test_parser_right_nests_tuple_literals_with_more_than_two_items() {
        let expr = crate::parser::build("{1 2 3 4}").expect("tuple literal should build");
        assert_eq!(expr.to_lisp(), "(do (tuple 1 (tuple 2 (tuple 3 4))))");
    }

    #[test]
    fn test_runtime_tuple_destructure_accepts_flat_surface_sugar() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let unpack (lambda {a b c} {a {b c}}))
                (unpack {1 2 3}))"#,
            true,
        );
        assert_eq!(output.trim(), "{ 1 { 2 3 } }");
    }

    #[test]
    fn test_parser_tuple_destructure_single_element_skips_tail() {
        let expr = crate::parser::build("(do (let {candidate_id} {[] 1}) candidate_id)")
            .expect("single-element tuple pattern should build");
        let built = expr.to_lisp();
        assert!(
            built.contains("(let candidate_id (fst"),
            "expected single-element tuple pattern to bind fst and skip snd, got: {}",
            built
        );
    }

    #[test]
    fn test_runtime_tuple_destructure_single_element_skips_tail() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let { candidate_id } { [] 1 })
                candidate_id)"#,
            true,
        );
        assert_eq!(output.trim(), "[]");
    }

    #[test]
    fn test_runtime_tuple_destructure_flat_pattern_keeps_right_nested_tail() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let { a b c } { 1 2 3 })
                [a b c])"#,
            true,
        );
        assert_eq!(output.trim(), "[1 2 3]");
    }

    #[test]
    fn test_runtime_specialized_literal_constructors_support_strings_and_ints() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let xs (strings "a" "b"))
                (let ys (integers 1 2 3))
                {xs ys})"#,
            true,
        );
        assert_eq!(output.trim(), "{ [\"a\" \"b\"] [1 2 3] }");
    }

    #[test]
    fn test_runtime_std_split_handles_multi_char_delimiters_with_while_scan() {
        let output = run_program_output_with_std_and_opts(r#"(split "--" "ab--cd--ef")"#, true);
        assert_eq!(output.trim(), "[\"ab\" \"cd\" \"ef\"]");
    }

    #[test]
    fn test_runtime_std_split_words_tokenizes_whitespace_while_split_spaces_preserves_fields() {
        let src = r#"[
            (split/spaces "one  two ")
            (split/words "  one\ttwo\nthree\rfour  ")
            (split/lines "one\n\ntwo")
          ]"#;
        assert_std_program_output_matches_with_and_without_optimizer(src);
        assert_eq!(
            run_program_output_with_std_and_opts(src, true).trim(),
            "[[\"one\" \"\" \"two\" \"\"] [\"one\" \"two\" \"three\" \"four\"] [\"one\" \"\" \"two\"]]"
        );
    }

    #[test]
    fn test_runtime_string_find_helpers_work() {
        let output = run_program_output_with_std_and_opts(
            r#"[
                (String/find "aa" ["bb" "aa" "cc" "aa"])
                (String/find/last "aa" ["bb" "aa" "cc" "aa"])
                (String/find "zz" ["bb" "aa" "cc" "aa"])
              ]"#,
            true,
        );
        assert_eq!(output.trim(), "[1 3 -1]");
    }

    #[test]
    fn test_runtime_later_block_local_lambda_does_not_shadow_earlier_top_level_lambda() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let parse (lambda (input) input))

                (block
                  (parse ""))

                (block
                  (let INPUT "1")
                  (let parse (lambda (input) (map String->Integer (split "," input))))
                  (let solve (lambda (notes) notes))
                  (solve (parse INPUT))))"#,
            true,
        );
        assert_eq!(output.trim(), "[1]");
    }

    #[test]
    fn test_runtime_block_is_lexical_but_can_mutate_outer_local() {
        let source = r#"(do
            (mut current 0)
            (if true
                (block
                  (let value 41)
                  (alter! current (+ value 1)))
                (block
                  (let value false)
                  (if value (alter! current 99) nil)))
            current)"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, false).trim(),
            "42"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true).trim(),
            "42"
        );
    }

    #[test]
    fn test_runtime_decimal_compound_assignment_macros() {
        let source = r#"(do
            (mut value 1.0)
            (+=. value 0.5)
            (-=. value 0.25)
            (*=. value 4.0)
            (/=. value 2.0)
            value)"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, false).trim(),
            "2.5"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true).trim(),
            "2.5"
        );
    }

    #[test]
    fn test_runtime_sequential_loops_can_reuse_index_name() {
        let source = r#"(do
            (mut total 0)
            (loop i (< i 3) (alter! total (+ total i)))
            (loop i (< i 3) (alter! total (+ total i)))
            total)"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, false).trim(),
            "6"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true).trim(),
            "6"
        );
    }

    #[test]
    fn test_infer_block_binding_does_not_escape_scope() {
        let expr = crate::parser::build("(do (block (let value 1) value) value)")
            .expect("input should build");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        let err = inferred.expect_err("block-local binding should not escape");
        assert!(
            err.contains("Undefined variable: value"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_runtime_std_join_does_not_duplicate_last_item() {
        let output = run_program_output_with_std_and_opts(
            r#"(join ", " (strings "Jill" "Tom" "Anthony"))"#,
            true,
        );
        assert_eq!(output.trim(), "Jill, Tom, Anthony");
    }

    #[test]
    fn test_runtime_nested_strings_render_with_quotes_to_preserve_spaces() {
        let output = run_program_output_with_std_and_opts(
            r#"{ (join "   " ["aa" "bb" "cc"])
                (split "      " "  sada       dsdasd ") }"#,
            true,
        );
        assert_eq!(output.trim(), r#"{ "aa   bb   cc" ["  sada" " dsdasd "] }"#);
    }

    #[test]
    fn test_lambda_grouped_params_multiple_body_forms_wrap_implicit_do() {
        let expr = crate::parser::build("(lambda (x) (print! x) (+ x 1))")
            .expect("grouped-param lambda with multiple body forms should build");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(lambda x (do (print! x) (+ x 1)))"),
            "expected implicit do-wrapped lambda body, got: {}",
            lisp
        );
    }

    #[test]
    fn test_lambda_grouped_params_multiple_body_forms_apply_let_destructuring_inside_implicit_do() {
        let expr = crate::parser::build("(lambda (x) (let {a b} {1 2}) (+ a b))")
            .expect("grouped-param lambda with implicit do tuple destructuring should build");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(let a (fst") && lisp.contains("(let b (snd"),
            "expected implicit do lambda body to run let destructuring transform, got: {}",
            lisp
        );
    }

    #[test]
    fn test_runtime_grouped_param_lambda_multiple_body_forms_execute_without_explicit_do() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let f (lambda (x)
                  (+ x 1)
                  (+ x 2)))
                (f 4))"#,
            true,
        );
        assert_eq!(output.trim(), "6");
    }

    #[test]
    fn test_literal_let_elision_respects_shadowing_lambda_parameter() {
        let output = run_program_output_with_std_and_opts(
            r#"
(let xs [1 2 3 4 5 6 7 8])
(let target 6)
(let search
  (lambda (xs target)
    (do
      (letrec bs
        (lambda (left right)
          (if (> left right) -1
            (do
              (let idx (/ (+ left right) 2))
              (let cur (get idx xs))
              (cond (= cur target) 1
                    (> target cur) (bs (+ idx 1) right)
                    (bs left (- idx 1)))))))
      (bs 0 (- (length xs) 1)))))
(search xs target)
"#,
            true,
        );
        assert_eq!(output.trim(), "1");
    }

    #[test]
    fn test_runtime_grouped_param_lambda_multiple_body_forms_allow_tuple_destructure_without_explicit_do(
    ) {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let f (lambda (x)
                  (let { a b } { 1 2 })
                  (+ a b x)))
                (f 4))"#,
            true,
        );
        assert_eq!(output.trim(), "7");
    }

    #[test]
    fn test_baked_cell_helper_macros_expand_to_core_ops() {
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program(
            r#"(do
                (&mut code "Hello")
                (let out (&get code))
                (&alter! code "World")
                (variable legacy 9)
                (+ (car legacy) (car code)))"#,
            defs,
        )
        .expect("program should build");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(let code (box (string 72 101 108 108 111)))"),
            "expected &mut to desugar through box, got: {}",
            lisp
        );
        assert!(
            lisp.contains("(let out (car code))"),
            "expected &get to desugar to car, got: {}",
            lisp
        );
        assert!(
            lisp.contains("(set! 0 (string 87 111 114 108 100) code)"),
            "expected &alter! to desugar to set! index 0, got: {}",
            lisp
        );
        assert!(
            lisp.contains("(let legacy (box 9))"),
            "expected variable to desugar through box, got: {}",
            lisp
        );
    }

    #[test]
    fn test_baked_malformed_mut_cell_macro_reports_error_instead_of_panicking() {
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let error = crate::parser::merge_std_and_program("(let x (&mut 10))", defs)
            .expect_err("malformed &mut should be rejected");
        assert!(
            error.contains("Macro '&mut' expected one of [2] args, got 1"),
            "unexpected malformed &mut error: {error}"
        );
        assert!(
            error.contains("in call (&mut 10)"),
            "macro errors should retain the malformed source call: {error}"
        );
    }

    #[test]
    fn test_legacy_cell_setter_names_are_ordinary_user_functions() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let set (lambda a b (+ a b)))
                (let =! (lambda a b (- a b)))
                [(set 20 22) (=! 20 22)])"#,
            true,
        );
        assert_eq!(output, "[42 -2]");
    }

    #[test]
    fn test_parser_malformed_desugar_forms_return_errors_instead_of_panicking() {
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        for (source, expected) in [
            ("(set!)", "set! requires at least 3 arguments"),
            ("(integer x)", "integer requires exactly 2 arguments"),
            ("(fixed x)", "fixed requires exactly 2 arguments"),
            (
                "(boolean x ())",
                "Boolean value must be a boolean expression",
            ),
            (
                "(|>)",
                "|> requires a value and at least one function stage",
            ),
            (
                "(<|)",
                "<| requires a value and at least one function stage",
            ),
        ] {
            let error = crate::parser::merge_std_and_program(source, defs.clone())
                .expect_err("malformed desugar form should be rejected");
            assert!(
                error.contains(expected),
                "{source} produced an unexpected error: {error}"
            );
        }
    }

    #[test]
    fn test_runtime_tuple_return_destructure_inside_loop_does_not_shadow_outer_mut() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let MOD 100000007)
                (let new-board (lambda size (do
                  (let board [])
                  (mut i 0)
                  (while (< i (* size size)) (do
                    (set! (length board) 0 board)
                    (alter! i (+ i 1))))
                  board)))
                (let step-and-hash (lambda board size weight (do
                  (let next (new-board size))
                  (mut acc weight)
                  { next (% acc MOD) })))
                (let SIZE 4)
                (let initial (new-board SIZE))
                (&mut STATE initial)
                (mut step 0)
                (mut acc 0)
                (while (< step 1) (do
                  (let { a b } (step-and-hash (&get STATE) SIZE (+ step 1)))
                  (&alter! STATE a)
                  (alter! acc (% (+ acc b) MOD))
                  (alter! step (+ step 1))))
                acc)"#,
            true,
        );
        assert_eq!(output.trim(), "1");
    }

    #[test]
    fn test_runtime_managed_mut_replacement_releases_old_value_and_keeps_new_value() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (&mut xs [1 2 3])
                (&alter! xs [4 5 6])
                (+ (get 0 (&get xs)) (length (&get xs))))"#,
            true,
        );
        assert_eq!(output.trim(), "7");
    }

    #[test]
    fn test_runtime_managed_mut_self_assignment_is_alias_safe() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (&mut xs [1 2 3])
                (&alter! xs (&get xs))
                (set! 0 9 (&get xs))
                (+ (get 0 (&get xs)) (length (&get xs))))"#,
            true,
        );
        assert_eq!(output.trim(), "12");
    }

    #[test]
    fn test_wat_managed_alter_releases_previous_owned_local() {
        let wat = compile_std_program_to_wat(
            r#"(do
                (&mut xs [1 2 3])
                (&alter! xs [4 5 6])
                (get 0 (&get xs)))"#,
            true,
        );
        let main = wat
            .split("(func (export \"main\")")
            .nth(1)
            .expect("main export should exist");
        assert!(
            main.contains("call $rc_release_vec"),
            "managed alter! must release the value previously owned by its local, got:\n{}",
            main
        );
    }

    #[test]
    fn test_wat_exact_fill_constructor_transfers_fresh_ownership_without_retain() {
        let wat = compile_std_program_to_wat(
            r#"(do
                (let make-board (lambda n (do
                  (let out [])
                  (mut i 0)
                  (while (< i n)
                    (set! (length out) 0 out)
                    (alter! i (+ i 1)))
                  out)))
                (let run (lambda () (do
                  (let board (make-board 16))
                  (length board))))
                (run))"#,
            true,
        );
        let run_fn = wat
            .split("(func $v_run")
            .nth(1)
            .expect("run function should exist")
            .split("\n  (func ")
            .next()
            .expect("run function body should exist");
        assert!(
            run_fn.contains("call $vec_new_zeroed_i32"),
            "exact fill should use the zeroed constructor, got:\n{}",
            run_fn
        );
        assert!(
            !run_fn.contains("call $rc_retain_vec"),
            "a fresh internal vector constructor must transfer ownership without an extra retain, got:\n{}",
            run_fn
        );
    }

    #[test]
    fn test_runtime_vector_of_mixed_tuple_literals_with_five_bools_and_string_compiles() {
        let output = run_program_output_with_std_and_opts(
            r#"(do (let xs [{ true false false true false "LK" }]) (length xs))"#,
            true,
        );
        assert_eq!(output.trim(), "1");
    }

    #[test]
    fn test_runtime_std_dec_log_and_aliases_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [
                  (=. (log 1.0) 0.0)
                  (and (>. (log 2.0) 0.68) (<. (log 2.0) 0.71))
                  (and (>. (log 8.0) 2.07) (<. (log 8.0) 2.09))
                  (>. (log 2.0) 0.0)
                  (=. (log 1.0) 0.0)
                ])"#,
            true,
        );
        assert_eq!(output.trim(), "[true true true true true]");
    }

    #[test]
    fn test_runtime_struct_dec_helpers_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [
                  (StructDec/scaled (StructDec/add (StructDec/new false 3 900) (StructDec/new false 0 200)))
                  (StructDec/scaled (StructDec/sub (StructDec/new false 3 100) (StructDec/new false 5 200)))
                  (StructDec/scaled (StructDec/mul (StructDec/new false 1 500) (StructDec/new false 2 0)))
                  (StructDec/scaled (StructDec/div (StructDec/new false 3 0) (StructDec/new false 2 0)))
                  (Bool->Int (StructDec/gt? StructDec/pi StructDec/e))
                ])"#,
            true,
        );
        assert_eq!(output.trim(), "[4100 -2100 3000 1500 1]");
    }

    #[test]
    fn test_runtime_struct_big_dec_helpers_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let a (StructBigDec/new-digits false (BigInt/new "12345678901234567890") (BigInt/new "987")))
                (let b (StructBigDec/new-digits false (BigInt [2]) (BigInt [5])))
                [
                  (StructBigDec->String (StructBigDec/new-digits false (BigInt [3]) (BigInt [1 4])))
                  (StructBigDec->String StructBigDec/pi)
                  (StructBigDec->String (StructBigDec/add a b))
                  (StructBigDec->String (StructBigDec/sub b a))
                  (StructBigDec->String (StructBigDec/mul b b))
                  (StructBigDec->String (StructBigDec/div/precision 6 b (StructBigDec/from-int 2)))
                  (if (StructBigDec/gt? StructBigDec/pi StructBigDec/e) "true" "false")
                ])"#,
            true,
        );
        assert_eq!(
            output.trim(),
            "[\"3.14\" \"3.141592653589793\" \"12345678901234567893.487\" \"-12345678901234567888.487\" \"6.25\" \"1.250000\" \"true\"]"
        );
    }

    #[test]
    fn test_lsp_base_environment_includes_macro_keywords() {
        let (_, _, signatures, _) = crate::lsp_native_core::build_base_environment(&[]);
        let signature = signatures
            .get("letmacro")
            .expect("letmacro should be exposed as an LSP special keyword");
        assert!(
            signature.contains("compile-time macro definition"),
            "unexpected letmacro signature: {}",
            signature
        );
    }

    #[test]
    fn test_lsp_base_environment_includes_contract_keywords() {
        let (_, _, signatures, _) = crate::lsp_native_core::build_base_environment(&[]);
        assert_eq!(
            signatures.get("sig").map(String::as_str),
            Some("name -> Type -> contract clauses... -> ()")
        );
        assert_eq!(
            signatures.get("let").map(String::as_str),
            Some("name -> value -> () (immutable binding)")
        );
        assert_eq!(
            signatures.get("letrec").map(String::as_str),
            Some("name -> value -> () (recursive immutable binding)")
        );
        assert_eq!(
            signatures.get("requires").map(String::as_str),
            Some("signature precondition clause")
        );
        assert_eq!(
            signatures.get("ensures").map(String::as_str),
            Some("signature postcondition clause")
        );
        assert_eq!(
            signatures.get("old").map(String::as_str),
            Some("postcondition call-entry snapshot: (old parameter)")
        );
    }

    #[test]
    fn test_lsp_symbol_prefix_at_position_keeps_namespace_slash() {
        let prefix = crate::lsp_native_core::symbol_prefix_at_position(
            "(let data/department_id 1)\ndata/",
            crate::lsp_native_core::CorePosition {
                line: 1,
                character: 5,
            },
        );
        assert_eq!(prefix.as_deref(), Some("data/"));
    }

    #[test]
    fn test_lsp_collects_letmacro_names_as_bound_symbols() {
        let exprs = crate::lsp_native_core
            ::parse_user_exprs_for_symbol_collection(
                "(do (letmacro unless (lambda cond body (qq (if (not (uq cond)) (uq body) nil)))) (unless false 1))"
            )
            .expect("macro program should parse for symbol collection");
        let mut names = std::collections::HashSet::new();
        crate::lsp_native_core::collect_user_bound_symbols_from_exprs(&exprs, &mut names);
        assert!(
            names.contains("unless"),
            "letmacro-bound names should be visible to LSP symbol collection"
        );
    }

    #[test]
    fn test_parser_macro_expansion_errors_include_call_context() {
        let err =
            crate::parser::build("(do (letmacro two (lambda a b (qq (+ (uq a) (uq b))))) (two 1))")
                .expect_err("macro arity mismatch should fail");
        assert!(
            err.contains("Macro 'two' expected one of [2] args"),
            "error should include macro arity expectation, got: {}",
            err
        );
        assert!(
            err.contains("(two 1)"),
            "error should include failing macro call, got: {}",
            err
        );
    }

    #[test]
    fn test_lsp_undefined_variable_suggestions_rank_typo_closest() {
        let suggestions = crate::lsp_native_core::suggest_undefined_variable_candidates(
            "Undefined variable: rnage",
            ["range", "reduce", "map", "window"].iter().copied(),
            3,
        );
        assert_eq!(suggestions.first().map(String::as_str), Some("range"));
    }

    #[test]
    fn test_lsp_undefined_variable_suggestions_append_only_for_undefined_variable_errors() {
        let unchanged = crate::lsp_native_core::append_undefined_variable_suggestions(
            "Cannot unify Int with Bool",
            ["range", "reduce", "map"].iter().copied(),
            3,
        );
        assert_eq!(unchanged, "Cannot unify Int with Bool");

        let with_hint = crate::lsp_native_core::append_undefined_variable_suggestions(
            "Undefined variable: mpa",
            ["map", "filter", "reduce"].iter().copied(),
            3,
        );
        assert!(
            with_hint.contains("Did you mean: map"),
            "got:\n{}",
            with_hint
        );
    }

    #[test]
    fn test_lsp_infer_error_ranges_unresolved_returns_empty_for_whole_file_fallback() {
        let text = "(map (lambda x x) [1 2 3])";
        let message = "Cannot unify Int with Bool";
        let ranges = crate::lsp_native_core::infer_error_ranges(text, message, None, None);
        assert!(
            ranges.is_empty(),
            "expected unresolved location to return empty ranges, got: {:?}",
            ranges
        );
    }

    #[test]
    fn test_lsp_infer_error_ranges_use_explicit_snippet_when_message_has_no_form() {
        let text = "(let INPUT 1)\n(let out (String->Integer INPUT))";
        let ranges = crate::lsp_native_core::infer_error_ranges(
            text,
            "String->Integer expected [Char] but got Int",
            None,
            Some("(String->Integer INPUT)"),
        );
        assert_eq!(ranges.len(), 1, "expected one range, got: {:?}", ranges);
        let range = ranges[0];
        assert_eq!(range.start.line, 1);
        assert_eq!(range.end.line, 1);
    }

    #[test]
    fn test_lsp_infer_error_ranges_use_parse_line_col() {
        let text = "(let x 1]\n";
        let message = "parse.delimiter_error: unexpected_closer\nparse.found: ']' at 1:9";
        let ranges = crate::lsp_native_core::infer_error_ranges(text, message, None, None);
        assert_eq!(ranges.len(), 1, "expected one range, got: {:?}", ranges);
        let range = ranges[0];
        assert_eq!(range.start.line, 0);
        assert_eq!(range.start.character, 8);
    }

    #[test]
    fn test_loop_while_desugars_to_do_body_with_trailing_nil() {
        let expr = crate::parser::build("(while false (+ 1 2))").expect("while should desugar");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(while false (do (+ 1 2) nil))"),
            "expected while to desugar to do body + trailing nil, got: {}",
            lisp
        );
    }

    #[test]
    fn test_parser_if_rejects_extra_branches() {
        let err = crate::parser::build("(if true 1 2 3 4 5 6)")
            .expect_err("if with extra branches should fail");
        assert!(
            err.contains("if expects 2 or 3 arguments after 'if'"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_parser_if_rejects_missing_then_branch() {
        let err =
            crate::parser::build("(if true)").expect_err("if without then branch should fail");
        assert!(
            err.contains("if expects 2 or 3 arguments after 'if'"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_loop_while_allows_mutating_body_without_lambda_argument() {
        let expr = crate::parser::build("(do (mut i 0) (while (< i 3) (alter! i (+ i 1))) i)")
            .expect("program should build");
        let (typ, _typed) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("program should infer");
        assert_eq!(typ.to_string(), "Int");
    }

    #[test]
    fn test_loop_while_multiple_body_forms_wrap_implicit_do() {
        let expr =
            crate::parser::build("(while (< i 3) (alter! i (+ i 1)) (alter! acc (+ acc i)))")
                .expect("while with multiple body forms should build");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(while (< i 3) (do (alter! i (+ i 1)) (alter! acc (+ acc i)) nil))"),
            "expected implicit do-wrapped while body, got: {}",
            lisp
        );
    }

    #[test]
    fn test_loop_while_multiple_body_forms_apply_let_destructuring() {
        let expr = crate::parser::build(
            "(do (mut i 0) (mut out 0) (while (< i 1) (let pair {1 2}) (let {a b} pair) (alter! out (+ a b)) (alter! i 1)) out)",
        )
        .expect("while body tuple destructuring should build");
        let lisp = expr.to_lisp();
        assert!(
            lisp.contains("(let a (fst"),
            "expected while body tuple destructuring to produce fst binding, got: {}",
            lisp
        );
        assert!(
            lisp.contains("(let b (snd"),
            "expected while body tuple destructuring to produce snd binding, got: {}",
            lisp
        );
        let (typ, _typed) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("while body tuple destructuring should infer");
        assert_eq!(typ.to_string(), "Int");
    }

    fn runtime_exec_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }

    struct ScopedEnvVar {
        key: &'static str,
        prev: Option<String>,
        wasi: Option<crate::wat::WasiOverrideGuard>,
    }

    impl ScopedEnvVar {
        fn set(key: &'static str, value: &str) -> Self {
            if let Some(wasi) = crate::wat::scoped_wasi_override(key, value) {
                return Self {
                    key,
                    prev: None,
                    wasi: Some(wasi),
                };
            }
            let prev = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self {
                key,
                prev,
                wasi: None,
            }
        }
    }

    impl Drop for ScopedEnvVar {
        fn drop(&mut self) {
            if self.wasi.is_some() {
                return;
            }
            if let Some(prev) = self.prev.as_ref() {
                std::env::set_var(self.key, prev);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn run_external_wat(wat: &str) -> Result<String, String> {
        let wasm = wat::parse_str(wat).map_err(|error| error.to_string())?;
        let path = std::env::temp_dir().join(format!(
            "que-test-{}-{:?}.wasm",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, wasm).map_err(|error| error.to_string())?;
        let output = std::process::Command::new("wasmtime")
            .arg("run")
            .arg(&path)
            .output()
            .map_err(|error| {
                format!("failed to run external wasmtime (install it to run tests): {error}")
            });
        let _ = std::fs::remove_file(path);
        let output = output?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
        }
    }

    fn run_program_output_unlocked(src: &str) -> String {
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let expr = crate::parser::build(src).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        run_external_wat(&wat).expect("program should run without trap")
    }

    fn run_program_error_unlocked(src: &str) -> String {
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let expr = crate::parser::build(src).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        run_external_wat(&wat).expect_err("program should fail at runtime")
    }

    fn run_program_error_with_debug_guards(src: &str) -> String {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _int_overflow = ScopedEnvVar::set("QUE_INT_OVERFLOW_CHECK", "1");
        let _dec_overflow = ScopedEnvVar::set("QUE_DEC_OVERFLOW_CHECK", "1");
        let _div_zero = ScopedEnvVar::set("QUE_DIV_ZERO_CHECK", "1");
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
        run_program_error_unlocked(src)
    }

    fn run_program_output(src: &str) -> String {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        run_program_output_unlocked(src)
    }

    fn run_program_error(src: &str) -> String {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        run_program_error_unlocked(src)
    }

    #[test]
    fn test_serialize_inside_recursive_closure_uses_guest_codec_not_a_capture() {
        let wat = compile_std_program_to_wat(
            r#"
(let search! (lambda (xs target)
  (letrec bs! (lambda (left right)
    (if (> left right) -1
      (do
        (let idx (/ (+ left right) 2))
        (let cur (get idx xs))
        (println! (serialize cur))
        (cond (= cur target) 1
              (< target cur) (bs! left (- idx 1))
              (bs! (+ idx 1) right))))))
  (bs! 0 (- (length xs) 1))))
(search! (range 1 100) 18)
"#,
            false,
        );

        assert!(wat.contains("call $__wasi_serialize_"));
        assert!(!wat.contains("Unsupported closure capture 'serialize'"));
    }

    fn compile_std_program_to_wat(src: &str, enable_optimizer: bool) -> String {
        let std_ast = crate::baked::load_ast();
        let expr = match std_ast {
            crate::parser::Expression::Apply(items) => {
                let mut defs = items[1..].to_vec();
                crate::externals::extend_with_builtin_host_externs(&mut defs)
                    .expect("builtin host externs should load");
                crate::parser::merge_std_and_program(src, defs).expect("program + std should merge")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        crate::wat::compile_program_to_wat_with_opts(&expr, enable_optimizer)
            .expect("program should compile")
    }

    fn named_wat_function<'a>(wat: &'a str, name: &str) -> &'a str {
        let marker = format!("  (func ${name}");
        let start = wat
            .find(&marker)
            .unwrap_or_else(|| panic!("missing WAT function ${name}"));
        let rest = &wat[start..];
        let end = rest[marker.len()..]
            .find("\n  (func ")
            .map(|offset| marker.len() + offset)
            .unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    fn test_wat_static_proofs_remove_only_proven_debug_arithmetic_guards() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _overflow = ScopedEnvVar::set("QUE_INT_OVERFLOW_CHECK", "1");
        let _analysis = ScopedEnvVar::set("QUEC_DEBUG_ANALYSIS", "1");
        let source = "(let safeadd (lambda x (if (and (>= x 0) (< x 10)) (+ x 2) x))) (let unknownadd (lambda y (+ y 1))) {(safeadd 1) (unknownadd 1)}";
        let wat = compile_std_program_to_wat(source, false);
        let safe = named_wat_function(&wat, "v_safeadd");
        let unknown = named_wat_function(&wat, "v_unknownadd");
        assert!(safe.contains("i32.add"), "{safe}");
        assert!(
            !safe.contains("i32.xor"),
            "proven arithmetic should omit its debug overflow guard:\n{safe}"
        );
        assert!(
            unknown.contains("i32.xor"),
            "unknown arithmetic must retain its debug overflow guard:\n{unknown}"
        );
    }

    #[test]
    fn test_wat_static_proofs_remove_only_proven_debug_bounds_guards() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
        let _analysis = ScopedEnvVar::set("QUEC_DEBUG_ANALYSIS", "1");
        let source = "(let safeget (lambda xs i (if (and (>= i 0) (< i (length xs))) (get i xs) 0))) (let unknownget (lambda ys j (get j ys))) {(safeget [1] 0) (unknownget [1] 0)}";
        let wat = compile_std_program_to_wat(source, false);
        let safe = named_wat_function(&wat, "v_safeget");
        let unknown = named_wat_function(&wat, "v_unknownget");
        assert!(safe.contains("i32.load"), "{safe}");
        assert_eq!(
            safe.matches("unreachable").count(),
            1,
            "proven access should omit its debug bounds guard (the remaining unreachable is the function tail sentinel):\n{safe}"
        );
        assert!(
            !safe.contains("call $vec_get_i32") && unknown.contains("call $vec_get_i32"),
            "unknown access must retain its debug bounds guard:\n{unknown}"
        );
    }

    #[test]
    fn test_wat_opt_proof_elides_only_proven_scalar_replacement_checks() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _proofs = ScopedEnvVar::set("QUE_OPT_PROOF_CODEGEN", "1");
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let source = r#"
(let replace! (lambda (i xs)
  (if (and (>= i 0) (< i (length xs)))
      (set! i 7 xs)
      nil)))
(let unknown! (lambda (j ys) (set! j 8 ys)))
{(replace! 1 [1 2]) (unknown! 1 [3 4])}
"#;
        let wat = compile_std_program_to_wat(source, true);
        let proven = named_wat_function(&wat, "v_replace_bang_");
        let unknown = named_wat_function(&wat, "v_unknown_bang_");
        assert!(
            proven.contains("i32.store"),
            "proven replacement should lower to a direct store:\n{proven}"
        );
        assert!(
            !proven.contains("i32.ne"),
            "proven replacement should omit the index-versus-length append check:\n{proven}"
        );
        assert!(
            unknown.contains("i32.ne")
                && (unknown.contains("call $vec_set_scalar_i32")
                    || unknown.contains("call $vec_set_scalar_materialized_i32")),
            "an unproved write must retain the append distinction and runtime setter:\n{unknown}"
        );
    }

    #[test]
    fn test_wat_recursive_range_proof_elides_scalar_set_helper() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _proofs = ScopedEnvVar::set("QUE_OPT_PROOF_CODEGEN", "1");
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let _tail_calls = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let source = r#"
(let xs [0 0 0 0])
(letrec fill! (lambda i
  (if (= i 4)
      nil
      (do
        (set! i 1 xs)
        (fill! (+ i 1))))))
(fill! 0)
xs
"#;
        let wat = compile_std_program_to_wat(source, true);
        let function = named_wat_function(&wat, "v_fill_bang_");
        assert!(
            function.contains("i32.store")
                && !function.contains("call $vec_set_scalar_i32")
                && !function.contains("call $vec_set_scalar_materialized_i32"),
            "a closed, unit-step recursive range should lower to a direct scalar store:\n{function}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "[1 1 1 1]"
        );
    }

    #[test]
    fn test_wat_opt_proof_keeps_set_append_at_length_semantics() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _proofs = ScopedEnvVar::set("QUE_OPT_PROOF_CODEGEN", "1");
        let source = "(let xs []) (set! (length xs) 7 xs) {xs (length xs)}";
        let wat = compile_std_program_to_wat(source, true);
        let main = wat
            .split("(func (export \"main\")")
            .nth(1)
            .expect("main export should exist");
        assert!(
            main.contains("call $vec_set_scalar_materialized_i32")
                || main.contains("call $vec_set_scalar_i32"),
            "append-at-length must retain the growing setter:\n{main}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "{ [7] 1 }"
        );
    }

    #[test]
    fn test_wat_opt_proof_inlines_proven_nonempty_pop_val() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _proofs = ScopedEnvVar::set("QUE_OPT_PROOF_CODEGEN", "1");
        let source = r#"
(let take-last! (lambda (xs)
  (if (> (length xs) 0) (pop-val! xs) -1)))
(let xs [1 2 3])
{(take-last! xs) xs}
"#;
        let wat = compile_std_program_to_wat(source, true);
        let function = named_wat_function(&wat, "v_take_dash_last_bang_");
        assert!(
            function.contains("call $vec_materialize_i32")
                && !function.contains("call $vec_pop_val_i32"),
            "a proven nonempty pop-val! should inline the transfer:\n{function}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "{ 3 [1 2] }"
        );
    }

    #[test]
    fn test_wat_monomorphizes_uniquely_used_polymorphic_vector_builder() {
        let src = r#"(let wrap (lambda x [x]))
(get 0 (wrap 7))"#;
        let wat = compile_std_program_to_wat(src, true);
        let wrap_wat = named_wat_function(&wat, "v_wrap");
        assert!(
            !wrap_wat.contains("call $vec_push_i32"),
            "a uniquely Int-instantiated polymorphic builder should use an exact scalar allocation:\n{wrap_wat}"
        );
        assert!(
            wrap_wat.contains("i32.store"),
            "specialized scalar builder should store directly:\n{wrap_wat}"
        );
        let debug_wat = compile_std_program_to_wat(src, false);
        let debug_wrap_wat = named_wat_function(&debug_wat, "v_wrap");
        assert!(
            debug_wrap_wat.contains("call $rc_retain")
                && !debug_wrap_wat.contains("call $rc_retain_vec"),
            "the debug/unoptimized path should retain conservative generic element handling:\n{debug_wrap_wat}"
        );
        assert_eq!(run_program_output_with_std_and_opts(src, true), "7");
    }

    #[test]
    fn test_wat_keeps_conflicting_polymorphic_uses_generic() {
        let src = r#"(let wrap (lambda x [x]))
(let ints (wrap 7))
(let nested (wrap [8]))
(+ (get 0 ints) (get 0 (get 0 nested)))"#;
        let wat = compile_std_program_to_wat(src, true);
        let wrap_wat = named_wat_function(&wat, "v_wrap");
        assert!(
            wrap_wat.contains("call $rc_retain")
                && !wrap_wat.contains("call $rc_retain_vec"),
            "mixed scalar/reference instantiations must retain generic element handling:\n{wrap_wat}"
        );
        assert_eq!(run_program_output_with_std_and_opts(src, true), "15");
    }

    fn run_program_error_with_std_unlocked(src: &str, enable_optimizer: bool) -> String {
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let wat = compile_std_program_to_wat(src, enable_optimizer);
        run_external_wat(&wat).expect_err("program should fail at runtime")
    }

    fn run_program_output_with_std_and_opts_unlocked(src: &str, enable_optimizer: bool) -> String {
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let wat = compile_std_program_to_wat(src, enable_optimizer);
        run_external_wat(&wat).expect("program should run without trap")
    }

    fn run_program_output_with_std_and_opts(src: &str, enable_optimizer: bool) -> String {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        run_program_output_with_std_and_opts_unlocked(src, enable_optimizer)
    }

    #[test]
    fn queue_reverse_exchanges_owned_vectors() {
        let src = r#"(do
                (let q (Vector->Que [0 1 2 3 4]))
                (let left (get 0 q))
                (let right (get 1 q))
                (Que/reverse! q)
                (push! 5 left)
                (push! 6 right)
                (Que->Vector q))"#;
        for opt in [false, true] {
            assert_eq!(
                run_program_output_with_std_and_opts(src, opt),
                "[6 4 3 2 1 0 5]"
            );
            let wat = compile_std_program_to_wat(src, opt);
            let swap = named_wat_function(&wat, "v_Que_slash_reverse_bang_");
            assert_eq!(swap.matches("call $vec_set_i32").count(), 2, "{swap}");
            assert!(
                !swap.contains("loop") && !swap.contains("vec_new") && !swap.contains("copy"),
                "{swap}"
            );
        }
    }

    #[test]
    fn queue_fresh_polymorphic_storage() {
        let src = r#"(do
                (let a (Que/new))
                (let b (Que/new))
                (let c (Que/new))
                (let d (Que/new))
                (Que/push! 1 a)
                (Que/push! 'x' b)
                (Que/push! "hi" c)
                (Que/push! [3 4] d)
                (Que/prepend! [1 2] d)
                (Que/reverse! d)
                (Que/pop! d)
                {(Que->Vector a) {(Que/first b) {(Que/first c) (Que->Vector d)}}})"#;
        for opt in [false, true] {
            assert_eq!(
                run_program_output_with_std_and_opts(src, opt),
                r#"{ [1] { (char 120) { "hi" [[3 4]] } } }"#
            );
        }
        let crate::parser::Expression::Apply(items) = crate::baked::load_ast() else {
            panic!("expected std definitions");
        };
        let invalid = "(do (let q (Que/new)) (Que/append! 7 q) (Que/push! true q) q)";
        let expr = crate::parser::merge_std_and_program(invalid, items[1..].to_vec()).unwrap();
        let err = crate::wat::compile_program_to_wat_with_opts(&expr, false).unwrap_err();
        assert!(err.contains("Bool") && err.contains("Int"), "{err}");
    }

    #[test]
    fn queue_constructor_captured_by_callback_is_fresh_per_call() {
        let src = r#"(map (lambda n (do
            (let q (Que/new))
            (Que/append! n q)
            (Que->Vector q))) [1 2 3])"#;
        for opt in [false, true] {
            assert_eq!(run_program_output_with_std_and_opts(src, opt), "[[1] [2] [3]]");
        }
    }

    #[test]
    fn queue_round_trip_and_balance() {
        let src = r#"(do
                (let round-trip (lambda xs (do
                    (let q (Vector->Que xs))
                    (let before (Que->Vector q))
                    (Que/balance! q)
                    [before (Que->Vector q)])))
                [(round-trip []) (round-trip [0]) (round-trip [0 1])
                 (round-trip [0 1 2]) (round-trip [0 1 2 3]) (round-trip [0 1 2 3 4])])"#;
        assert_eq!(run_program_output_with_std_and_opts(src, true),
                "[[[] []] [[0] [0]] [[0 1] [0 1]] [[0 1 2] [0 1 2]] [[0 1 2 3] [0 1 2 3]] [[0 1 2 3 4] [0 1 2 3 4]]]");
    }

    #[test]
    fn queue_checked_bounds_and_parentheses() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
        for read in [
            "(Que/first q)",
            "(Que/last q)",
            "(Que/get 0 q)",
            "(Que/at -1 q)",
            "(Que/get -1 full)",
            "(Que/get 2 full)",
            "(Que/at -3 full)",
        ] {
            let src = format!(
                "(do (let full (Vector->Que [1 2])) (let q (Vector->Que [3])) (Que/empty! q) {read})"
            );
            let err = run_program_error_with_std_unlocked(&src, false);
            assert!(
                err.contains("unreachable") || err.contains("bounds"),
                "{read}: {err}"
            );
        }
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(
                include_str!("../examples/demo/06-queue-parentheses.que"),
                true
            ),
            "[true true false false]"
        );
    }

    #[test]
    fn queue_mixed_operations_match_vector_model() {
        // Empty and singleton transitions, double reversal and opposite-end drains.
        let mut ops = vec![
            4, 2, 3, 0, 4, 2, 0, 3, 1, 2, 1, 3, 0, 0, 0, 1, 0, 4, 4, 4, 1, 0, 2, 3, 6,
        ];
        for (add, remove) in [(0, 2), (1, 3)] {
            ops.extend([add; 17]);
            ops.extend([4, 4]);
            ops.extend([remove; 17]);
        }
        let mut seed = 12345u32;
        for _ in 0..256 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ops.push([0, 0, 0, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 6][(seed >> 16) as usize % 14]);
        }
        let mut model = Vec::new();
        let mut trace = Vec::new();
        for (i, &op) in ops.iter().enumerate() {
            match op {
                0 => model.push(i),
                1 => model.insert(0, i),
                2 if !model.is_empty() => {
                    model.remove(0);
                }
                3 => {
                    model.pop();
                }
                4 => model.reverse(),
                6 => model.clear(),
                _ => {}
            }
            trace.push(model.len());
            trace.extend_from_slice(&model);
            for &v in &model {
                trace.extend([v, v]);
            }
            if !model.is_empty() {
                trace.extend([model[0], *model.last().unwrap()]);
            }
        }
        let src = r#"(do
                (let ops OPS)
                (let q (Que/new))
                (let trace [])
                (mut i 0)
                (while (< i (length ops)) (do
                    (let op (get i ops))
                    (cond
                        (= op 0) (Que/append! i q)
                        (= op 1) (Que/prepend! i q)
                        (= op 2) (Que/deque! q)
                        (= op 3) (Que/pop! q)
                        (= op 4) (Que/reverse! q)
                        (= op 5) (do (Que/balance! q) nil)
                        (Que/empty! q))
                    (let n (Que/length q))
                    (push! n trace)
                    (let xs (Que->Vector q))
                    (mut j 0)
                    (while (< j (length xs)) (do
                        (push! (get j xs) trace)
                        (alter! j (+ j 1))))
                    (alter! j 0)
                    (while (< j n) (do
                        (push! (Que/get j q) trace)
                        (push! (Que/at (- j n) q) trace)
                        (alter! j (+ j 1))))
                    (if (Que/empty? q) nil (do
                        (push! (Que/first q) trace)
                        (push! (Que/last q) trace)))
                    (alter! i (+ i 1))))
                trace)"#
            .replace("OPS", &format!("{ops:?}").replace(',', ""));
        let expected = format!("{trace:?}").replace(',', "");
        for opt in [false, true] {
            assert_eq!(run_program_output_with_std_and_opts(&src, opt), expected);
        }
    }

    fn assert_std_program_output_matches_with_and_without_optimizer(src: &str) {
        let output_no_opts = run_program_output_with_std_and_opts(src, false);
        let output_with_opts = run_program_output_with_std_and_opts(src, true);
        assert_eq!(
            output_with_opts, output_no_opts,
            "optimizer output must match non-optimized output"
        );
    }

    #[test]
    fn test_standard_option_lookup_apis_distinguish_present_and_missing_values() {
        let source = r#"(do
            (let xs [10 20 30])
            (let table (Table/new))
            (Table/set! "answer" 42 table)
            {
              (match (get* 1 xs) None -1 (Some value) value)
              (match (Vector/get* 9 xs) None -1 (Some value) value)
              (match (at* -1 xs) None -1 (Some value) value)
              (match (Vector/at* -4 xs) None -1 (Some value) value)
              (match (find* (lambda (value) (= value 20)) xs) None -1 (Some index) index)
              (match (Vector/find* (lambda (value) (= value 99)) xs) None -1 (Some index) index)
              (match (Table/get* "answer" table) None -1 (Some value) value)
              (match (Table/get* "missing" table) None -1 (Some value) value)
            })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 20 { -1 { 30 { -1 { 1 { -1 { 42 -1 } } } } } } }"
        );
    }

    #[test]
    fn test_standard_option_type_hint_keeps_enum_for_deserialization() {
        let source = r#"(do
            (sig value (Option Int))
            (let value (deserialize "Option{ Some 3 }"))
            (match value
              None 0
              (Some item) item))"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "3");
    }

    #[test]
    fn test_library_regex_engine_matches_in_debug_and_optimized_execution() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let source = include_str!("../tests/library/regex-engine.que");

        let debug = {
            let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
            run_program_output_with_std_and_opts_unlocked(source, false)
        };
        let optimized = {
            let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
            run_program_output_with_std_and_opts_unlocked(source, true)
        };

        assert_eq!(debug, "[[177 177 0 0 1 1]]");
        assert_eq!(optimized, debug);
    }

    #[test]
    fn test_library_regex_public_predicates_reject_malformed_program_data() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let source = r#"
(let malformed [])
{
  (String/regex/valid? malformed)
  (String/regex/matches? malformed "text")
  (String/regex/contains? malformed "text")
}
"#;

        let debug = {
            let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
            run_program_output_with_std_and_opts_unlocked(source, false)
        };
        let optimized = {
            let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
            run_program_output_with_std_and_opts_unlocked(source, true)
        };

        assert_eq!(debug, "{ false { false false } }");
        assert_eq!(optimized, debug);
    }

    #[test]
    fn test_data_last_core_vector_operations_match_optimized_execution() {
        let source = r#"(do
            (let xs [])
            (capacity! 4 xs)
            (push! 10 xs)
            (set! 0 20 xs)
            { (get 0 xs) (cdr 0 xs) })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ 20 [20] }"
        );
    }

    #[test]
    fn test_library_fill_and_vector_new_visit_indices_from_zero_in_order() {
        let source = r#"
{
  (fill 5 (lambda i i))
  (Vector/new (lambda i i) 5)
}
"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ [0 1 2 3 4] [0 1 2 3 4] }"
        );
    }

    /// Small, source-file-backed programs which must preserve their observable
    /// result across the optimizer boundary. Keep regressions here when the
    /// shape is useful beyond one optimizer pass: this is our first line of
    /// defence against a fast program that quietly computes a different value.
    fn optimizer_correctness_corpus() -> &'static [(&'static str, &'static str, &'static str)] {
        &[
            (
                "pipeline-basics",
                include_str!("../tests/optimizer/pipeline-basics.que"),
                "220",
            ),
            (
                "wrapper-segments",
                include_str!("../tests/optimizer/wrapper-segments.que"),
                "15664",
            ),
            (
                "closures-and-managed-values",
                include_str!("../tests/optimizer/closures-and-managed-values.que"),
                "21",
            ),
            (
                "table-sort-pipeline",
                include_str!("../tests/optimizer/table-sort-pipeline.que"),
                "6",
            ),
            (
                "mutation-and-counted-loops",
                include_str!("../tests/optimizer/mutation-and-counted-loops.que"),
                "10416",
            ),
            (
                "structural-recursion",
                include_str!("../tests/optimizer/structural-recursion.que"),
                "45",
            ),
            (
                "nested-managed-pipeline",
                include_str!("../tests/optimizer/nested-managed-pipeline.que"),
                "1514",
            ),
        ]
    }

    #[test]
    fn test_optimizer_correctness_corpus_matches_unoptimized_semantics() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        for (name, source, expected) in optimizer_correctness_corpus() {
            let unoptimized = run_program_output_with_std_and_opts_unlocked(source, false);
            let optimized = run_program_output_with_std_and_opts_unlocked(source, true);
            assert_eq!(
                unoptimized.trim(),
                *expected,
                "optimizer corpus fixture '{name}' changed its baseline result"
            );
            assert_eq!(
                optimized, unoptimized,
                "optimizer changed observable output for corpus fixture '{name}'"
            );
        }
    }

    fn run_compiled_wat_no_result(wat_src: &str) {
        let wasm_bytes = wat::parse_str(wat_src).expect("wat should encode to wasm");
        let path = std::env::temp_dir().join(format!("que-bench-{}.wasm", std::process::id()));
        std::fs::write(&path, wasm_bytes).expect("benchmark wasm should stage");
        let status = std::process::Command::new("wasmtime")
            .args(["run", "--invoke", "main"])
            .arg(&path)
            .status()
            .expect("external wasmtime should start");
        let _ = std::fs::remove_file(path);
        assert!(status.success(), "benchmark module should run");
    }

    fn benchmark_wat_execution_only(
        label: &str,
        wat_src: &str,
        iterations: usize,
    ) -> std::time::Duration {
        use std::time::Instant;

        assert!(iterations > 0, "benchmark iterations must be > 0");

        // Warm the compiled path once before timing.
        run_compiled_wat_no_result(wat_src);

        let mut best = std::time::Duration::MAX;
        for _ in 0..iterations {
            let start = Instant::now();
            run_compiled_wat_no_result(wat_src);
            let elapsed = start.elapsed();
            if elapsed < best {
                best = elapsed;
            }
        }

        eprintln!("[bench] {} | exec_best={:?}", label, best);
        best
    }

    fn benchmark_std_program(
        label: &str,
        src: &str,
        iterations: usize,
    ) -> (std::time::Duration, std::time::Duration, String) {
        assert!(iterations > 0, "benchmark iterations must be > 0");

        let output_no_opts = run_program_output_with_std_and_opts(src, false);
        let output_with_opts = run_program_output_with_std_and_opts(src, true);
        assert_eq!(
            output_with_opts, output_no_opts,
            "benchmark '{}' output mismatch between optimized and non-optimized runs",
            label
        );

        let wat_no_opts = compile_std_program_to_wat(src, false);
        let wat_with_opts = compile_std_program_to_wat(src, true);

        let best_no_opts =
            benchmark_wat_execution_only(&format!("{} (no opts)", label), &wat_no_opts, iterations);
        let best_with_opts =
            benchmark_wat_execution_only(&format!("{} (opts)", label), &wat_with_opts, iterations);

        eprintln!(
            "[bench] {} | exec_no_opts_best={:?} | exec_opts_best={:?} | speedup={:.2}x",
            label,
            best_no_opts,
            best_with_opts,
            best_no_opts.as_secs_f64() / best_with_opts.as_secs_f64()
        );

        (best_no_opts, best_with_opts, output_with_opts)
    }

    #[test]
    fn test_runtime_managed_call_return_may_alias_argument() {
        let src = r#"(do
          (let pick-small (lambda a b (if (BigInt/lt? a b) a b)))
          (let best [(BigInt/new "99")])
          (set! 0 (pick-small (BigInt/new "35") (car best)) best)
          (Digits->Chars (BigInt/digits (car best))))"#;

        assert_eq!(run_program_output_with_std_and_opts(src, false), "35");
        assert_eq!(run_program_output_with_std_and_opts(src, true), "35");
    }

    #[test]
    fn test_runtime_projected_managed_return_survives_local_cleanup() {
        let src = r#"(do
          (let keep (lambda value (do (let result [value]) (car result))))
          (let v (keep (BigInt/new "81")))
          (let before (Digits->Chars (BigInt/digits v)))
          (let u (keep v))
          [before (Digits->Chars (BigInt/digits v)) (Digits->Chars (BigInt/digits u))])"#;

        assert_eq!(
            run_program_output_with_std_and_opts(src, false),
            "[\"81\" \"81\" \"81\"]"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(src, true),
            "[\"81\" \"81\" \"81\"]"
        );
    }

    #[test]
    fn test_loop_range_runtime_produces_expected_sequence() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let xs [])
                (loop/range/exclusive i 0 10 (push! i xs))
                xs)"#,
            true,
        );
        assert_eq!(output, "[0 1 2 3 4 5 6 7 8 9]");
    }

    #[test]
    fn test_cons_builtin_concatenates_vectors_without_std() {
        let output = run_program_output(r#"(cons [ 1 2 3 ] [ 4 5 6 ])"#);
        assert_eq!(output, "[1 2 3 4 5 6]");
    }

    #[test]
    fn test_cons_builtin_preferred_over_std_definition() {
        let output = run_program_output_with_std_and_opts(r#"(cons [ 1 2 ] [ 3 4 ])"#, true);
        assert_eq!(output, "[1 2 3 4]");
    }

    #[test]
    fn test_runtime_pop_val_returns_last_and_mutates_vector() {
        let output = run_program_output_with_std_and_opts(
            r#"(let xs [1 2 3])
{ (pop-val! xs) xs }"#,
            true,
        );
        assert_eq!(output, "{ 3 [1 2] }");
    }

    #[test]
    fn test_runtime_pull_remains_pop_val_alias() {
        let output = run_program_output_with_std_and_opts(
            r#"(let xs [1 2 3])
{ (pop-val! xs) xs }"#,
            true,
        );
        assert_eq!(output, "{ 3 [1 2] }");
    }

    #[test]
    fn test_runtime_vector_pop_val_aliases_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(let xs [1 2 3])
{ (Vector/pop-val! xs) (Vector/pull! xs) xs }"#,
            true,
        );
        assert_eq!(output, "{ 3 { 2 [1] } }");
    }

    #[test]
    fn test_top_level_effectful_binding_preserves_prior_alias_snapshot_order() {
        // Top-level value defs are usually cached helpers.  The cache order
        // must not let the pop run before the earlier get merely because the
        // helper names have a different hash-map order.
        let source = r#"(let heap [[0 0]])
(let popped (get 0 heap))
(let last (Vector/pop-val! heap))
[popped last]"#;

        assert_eq!(
            run_program_output_with_std_and_opts(source, false),
            "[[0 0] [0 0]]"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[[0 0] [0 0]]"
        );
    }

    #[test]
    #[ignore = "manual benchmark"]
    fn bench_runtime_map_filter_reduce_pipeline() {
        let src = r#"(do
            (let xs (range 1 20000))
            (|> xs
                (map (lambda x (+ x 1)))
                (filter (lambda x (even? x)))
                (reduce (lambda a x (+ a x)) 0)))"#;
        let (_, _, output) = benchmark_std_program("map-filter-reduce", src, 3);
        assert!(!output.is_empty(), "benchmark output should not be empty");
    }

    #[test]
    #[ignore = "manual benchmark"]
    fn bench_runtime_string_split_join_pipeline() {
        let src = r#"(do
            (let lines
              (map
                (lambda n (cons "row-" (Integer->String n) ",open,US"))
                (range 1 2500)))
            (let blob (join ['\n'] lines))
            (|> blob
                (split ['\n'])
                (map (lambda row
                       (|> row
                           (split ",")
                           (join "|"))))
                length))"#;
        let (_, _, output) = benchmark_std_program("string-split-join", src, 3);
        assert_eq!(output, "2500");
    }

    #[test]
    #[ignore = "manual benchmark"]
    fn bench_runtime_table_grouping_workload() {
        let src = r#"(do
            (let ids (range 0 12000))
            (let teams (map (lambda x (if (= (% x 3) 0) "Blue" (if (= (% x 3) 1) "Red" "Green"))) ids))
            (Table/entries
              (reduce/i (lambda (a team i)
                          (let id (Integer->String (get i ids)))
                            (if (Table/has? team a)
                                (push! (Table/get-unsafe team a) id)
                                (Table/set! a team [id]))
                            a)
                        (Table/new)
                        teams)))"#;
        let (_, _, output) = benchmark_std_program("table-grouping", src, 3);
        assert!(
            output.contains("Blue"),
            "grouping benchmark should contain grouped keys"
        );
    }

    #[test]
    #[ignore = "manual benchmark"]
    fn bench_runtime_graph_cycle_workload() {
        let src = r#"(do
            (let from (map (lambda x (cons "U" (Integer->String x))) (range 1 40)))
            (let to (map (lambda x (cons "U" (Integer->String (+ 1 (% x 39))))) (range 1 40)))
            (let rows (range 0 (- (length from) 1)))
            (graph/has-cycle? rows from to))"#;
        let (_, _, output) = benchmark_std_program("graph-cycle", src, 3);
        assert_eq!(output, "true");
    }

    #[test]
    fn test_runtime_table_update_sets_initial_and_updates_existing_value() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let counts (Table/new))
                (Table/update! "US" 1 (lambda n (+ n 1)) counts)
                (Table/update! "US" 1 (lambda n (+ n 1)) counts)
                (Table/get-unsafe "US" counts))"#,
            true,
        );
        assert_eq!(output, "2");
    }

    #[test]
    fn test_runtime_table_update_or_chooses_missing_and_present_branches() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let counts (Table/new))
                (Table/update-or! "US" (lambda 10) (lambda n (+ n 1)) counts)
                (Table/update-or! "US" (lambda 10) (lambda n (+ n 1)) counts)
                (Table/get-unsafe "US" counts))"#,
            true,
        );
        assert_eq!(output, "11");
    }

    #[test]
    fn test_runtime_table_push_or_builds_grouped_vectors() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let groups (Table/new))
                (Table/push-or! "blue" "A" groups)
                (Table/push-or! "blue" "B" groups)
                (Table/push-or! "red" "C" groups)
                { (Table/get-unsafe "blue" groups) (Table/get-unsafe "red" groups) })"#,
            true,
        );
        assert_eq!(output, "{ [\"A\" \"B\"] [\"C\"] }");
    }

    #[test]
    fn test_runtime_signed_bigint_new_add_and_sub_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let a (SignedBigInt/new "-25"))
                (let b (SignedBigInt/new "7"))
                { (SignedBigInt/add a b) (SignedBigInt/sub b (SignedBigInt/new "25")) })"#,
            true,
        );
        assert_eq!(
            output,
            "{ SignedBigInt{ negative? true digits BigInt{ digits [1 8]}} SignedBigInt{ negative? true digits BigInt{ digits [1 8]}} }"
        );
    }

    #[test]
    fn test_runtime_signed_bigint_mul_and_zero_normalization_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let a (SignedBigInt/new "-25"))
                (let b (SignedBigInt/new "-4"))
                { (SignedBigInt/mul a b) (SignedBigInt/new "-0") })"#,
            true,
        );
        assert_eq!(
            output,
            "{ SignedBigInt{ negative? false digits BigInt{ digits [1 0 0]}} SignedBigInt{ negative? false digits BigInt{ digits [0]}} }"
        );
    }

    #[test]
    fn test_runtime_signed_bigint_comparisons_work() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let a (SignedBigInt/new "-25"))
                (let b (SignedBigInt/new "7"))
                { (SignedBigInt/lt? a b) (SignedBigInt/gte? b a) (SignedBigInt/equal? (SignedBigInt/new "-0") SignedBigInt/zero) })"#,
            true,
        );
        assert_eq!(output, "{ true { true true } }");
    }

    #[test]
    fn test_runtime_signed_bigint_div_truncates_toward_zero() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                { (SignedBigInt/div (SignedBigInt/new "-7") (SignedBigInt/new "3"))
                  (SignedBigInt/div (SignedBigInt/new "7") (SignedBigInt/new "-3"))
                  (SignedBigInt/div (SignedBigInt/new "-7") (SignedBigInt/new "-3")) })"#,
            true,
        );
        assert_eq!(
            output,
            "{ SignedBigInt{ negative? true digits BigInt{ digits [2]}} { SignedBigInt{ negative? true digits BigInt{ digits [2]}} SignedBigInt{ negative? false digits BigInt{ digits [2]}} } }"
        );
    }

    #[test]
    fn test_runtime_signed_bigint_to_string_formats_sign_and_zero() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                { (SignedBigInt->String (SignedBigInt/new "-25"))
                  (SignedBigInt->String (SignedBigInt/new "7"))
                  (SignedBigInt->String (SignedBigInt/new "-0")) })"#,
            true,
        );
        assert_eq!(output, "{ \"-25\" { \"7\" \"0\" } }");
    }

    #[test]
    fn test_runtime_bigint_mod_returns_unsigned_remainder() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                { (BigInt/mod (BigInt [7]) (BigInt [3]))
                  (BigInt/mod (BigInt [2 5]) (BigInt [7])) })"#,
            true,
        );
        assert_eq!(output, "{ BigInt{ digits [1]} BigInt{ digits [4]} }");
    }

    fn assert_std_integer_division_trap(source: &str) {
        // Other runtime tests change the process-wide guard setting.
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (guard, expected) in [
            ("0", "divide by zero"),
            ("1", "integer divide/modulo by zero (QUE_DIV_ZERO_CHECK)"),
        ] {
            let _div_zero = ScopedEnvVar::set("QUE_DIV_ZERO_CHECK", guard);
            for enable_optimizer in [false, true] {
                let error = run_program_error_with_std_unlocked(source, enable_optimizer);
                assert!(
                    error.contains(expected),
                    "{source} (guard={guard}, optimizer={enable_optimizer}): expected {expected}, got {error}"
                );
            }
        }
    }

    #[test]
    fn test_runtime_bigint_unsigned_underflow_and_zero_division_trap() {
        let underflow = r#"(BigInt/sub BigInt/zero BigInt/one)"#;
        let division_by_zero = r#"(BigInt/div (BigInt [1 2]) BigInt/zero)"#;
        let signed_division_by_zero =
            r#"(SignedBigInt/div (SignedBigInt/new "12") SignedBigInt/zero)"#;
        for source in [underflow, division_by_zero, signed_division_by_zero] {
            assert_std_integer_division_trap(source);
        }
    }

    #[test]
    fn test_runtime_struct_big_dec_division_preserves_divisor_sign_and_traps_on_zero() {
        let source = r#"(do
            (let negative-a (StructBigDec/from-scaled 2 (SignedBigInt/new "-5000")))
            (let negative-b (StructBigDec/from-scaled 3 (SignedBigInt/new "-25000")))
            (let positive-a (StructBigDec/from-scaled 2 (SignedBigInt/new "5000")))
            { (StructBigDec->String (StructBigDec/div/precision 2 negative-a negative-b))
              (StructBigDec->String (StructBigDec/div/precision 2 positive-a negative-b)) })"#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ \"2.00\" \"-2.00\" }"
        );

        let division_by_zero = r#"(StructBigDec/div (StructBigDec/from-int 12) StructBigDec/zero)"#;
        assert_std_integer_division_trap(division_by_zero);
    }

    #[test]
    fn test_runtime_signed_bigint_mod_matches_truncate_toward_zero_division() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                { (SignedBigInt->String (SignedBigInt/mod (SignedBigInt/new "-7") (SignedBigInt/new "3")))
                  (SignedBigInt->String (SignedBigInt/mod (SignedBigInt/new "7") (SignedBigInt/new "-3")))
                  (SignedBigInt->String (SignedBigInt/mod (SignedBigInt/new "-7") (SignedBigInt/new "-3"))) })"#,
            true,
        );
        assert_eq!(output, "{ \"-1\" { \"1\" \"-1\" } }");
    }

    #[test]
    fn test_runtime_signed_bigint_floor_division_rounds_down() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [ (SignedBigInt->String (SignedBigInt/div/floor (SignedBigInt/new "-7") (SignedBigInt/new "3")))
                  (SignedBigInt->String (SignedBigInt/div/floor (SignedBigInt/new "7") (SignedBigInt/new "-3")))
                  (SignedBigInt->String (SignedBigInt/div/floor (SignedBigInt/new "-7") (SignedBigInt/new "-3")))
                  (SignedBigInt->String (SignedBigInt/div/floor (SignedBigInt/new "7") (SignedBigInt/new "3"))) ])"#,
            true,
        );
        assert_eq!(output, "[\"-3\" \"-3\" \"2\" \"2\"]");
    }

    #[test]
    fn test_runtime_signed_bigint_ceil_division_rounds_up() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [ (SignedBigInt->String (SignedBigInt/div/ceil (SignedBigInt/new "-7") (SignedBigInt/new "3")))
                  (SignedBigInt->String (SignedBigInt/div/ceil (SignedBigInt/new "7") (SignedBigInt/new "-3")))
                  (SignedBigInt->String (SignedBigInt/div/ceil (SignedBigInt/new "-7") (SignedBigInt/new "-3")))
                  (SignedBigInt->String (SignedBigInt/div/ceil (SignedBigInt/new "7") (SignedBigInt/new "3"))) ])"#,
            true,
        );
        assert_eq!(output, "[\"-2\" \"-2\" \"3\" \"3\"]");
    }

    #[test]
    fn test_runtime_signed_bigint_pow_handles_sign_and_zero_exponent() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [ (SignedBigInt->String (SignedBigInt/pow (SignedBigInt/new "-2") 5))
                  (SignedBigInt->String (SignedBigInt/pow (SignedBigInt/new "-2") 4))
                  (SignedBigInt->String (SignedBigInt/pow (SignedBigInt/new "-2") 0)) ])"#,
            true,
        );
        assert_eq!(output, "[\"-32\" \"16\" \"1\"]");
    }

    #[test]
    fn test_runtime_signed_bigint_expt_handles_bigint_exponents() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                [ (SignedBigInt->String (SignedBigInt/expt (SignedBigInt/new "-2") (BigInt [5])))
                  (SignedBigInt->String (SignedBigInt/expt (SignedBigInt/new "-2") (BigInt [4])))
                  (SignedBigInt->String (SignedBigInt/expt (SignedBigInt/new "-2") (BigInt [0]))) ])"#,
            true,
        );
        assert_eq!(output, "[\"-32\" \"16\" \"1\"]");
    }

    #[test]
    fn test_runtime_signed_bigint_square_keeps_positive_result() {
        let output = run_program_output_with_std_and_opts(
            r#"(SignedBigInt->String (SignedBigInt/square (SignedBigInt/new "-12")))"#,
            true,
        );
        assert_eq!(output, "144");
    }

    #[test]
    fn test_runtime_signed_bigint_range_builds_ascending_sequence() {
        let output = run_program_output_with_std_and_opts(
            r#"(map SignedBigInt->String (SignedBigInt/range (SignedBigInt/new "-2") (SignedBigInt/new "2")))"#,
            true,
        );
        assert_eq!(output, "[\"-2\" \"-1\" \"0\" \"1\" \"2\"]");
    }

    #[test]
    fn test_runtime_signed_bigint_sum_and_product_fold_values() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let xs [ (SignedBigInt/new "-2") (SignedBigInt/new "3") (SignedBigInt/new "4") ])
                [ (SignedBigInt->String (SignedBigInt/sum xs))
                  (SignedBigInt->String (SignedBigInt/product xs)) ])"#,
            true,
        );
        assert_eq!(output, "[\"5\" \"-24\"]");
    }

    #[test]
    fn test_runtime_bigint_tuple_rows_survive_loop_local_cleanup() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let input "seed-to-soil map:
10 20 3")
                (let parse-number (lambda text (BigInt/new text)))
                (let parse-map
                  (lambda section
                    (do
                      (let lines (split ['\n'] section))
                      (let out [])
                      (mut i 1)
                      (while (< i (length lines))
                        (do
                          (let line (Vector/get-unsafe i lines))
                          (if (not-empty? line)
                            (block
                              (let [dst src len] (map parse-number (split/words line)))
                              (push! { dst src len } out)))
                          (++ i)))
                      out)))
                (let rows (parse-map input))
                (let apply-map-to-value
                  (lambda value rows
                    (do
                      (let result [value])
                      (mut found false)
                      (mut i 0)
                      (while (< i (length rows))
                        (do
                          (let {dst src len} (Vector/get-unsafe i rows))
                          (unless found
                            (if (BigInt/lte? src value)
                              (if (BigInt/lt? value (BigInt/add src len))
                                (do
                                  (Vector/set! 0 (BigInt/add dst (BigInt/sub value src)) result)
                                  (alter! found true)))))
                          (++ i)))
                      (Vector/get-unsafe 0 result))))
                (Digits->Chars (BigInt/digits (apply-map-to-value (BigInt/new "20") rows))))"#,
            true,
        );
        assert_eq!(output, "10");
    }

    #[test]
    fn test_runtime_inline_zip_map_pipeline_with_distinct_lambda_names_works() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let { candidate_id skill } {
                  [123 123 123 234 234 234 345 345]
                  ["Python" "Tableau" "PostgreSQL" "R" "PowerBI" "SQL Server" "Python" "Tableau"]
                })
                (|> (zip { candidate_id skill })
                    (map (lambda { cid sk } { cid sk }))))"#,
            true,
        );
        assert_eq!(
            output,
            r#"[{ 123 "Python" } { 123 "Tableau" } { 123 "PostgreSQL" } { 234 "R" } { 234 "PowerBI" } { 234 "SQL Server" } { 345 "Python" } { 345 "Tableau" }]"#
        );
    }

    #[test]
    fn test_runtime_while_multiple_body_forms_execute_without_explicit_do() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (mut i 0)
                (mut acc 0)
                (while (< i 3)
                  (alter! acc (+ acc i))
                  (alter! i (+ i 1)))
                acc)"#,
            true,
        );
        assert_eq!(output, "3");
    }

    #[test]
    fn test_runtime_while_multiple_body_forms_tuple_destructuring() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (mut i 0)
                (mut out 0)
                (while (< i 1)
                  (let pair {1 2})
                  (let {a b} pair)
                  (alter! out (+ a b))
                  (alter! i 1))
                out)"#,
            true,
        );
        assert_eq!(output, "3");
    }

    #[test]
    fn test_runtime_inline_zip_map_pipeline_shadowing_regression() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let { candidate_id skill } {
                  [123 123 123 234 234 234 345 345]
                  ["Python" "Tableau" "PostgreSQL" "R" "PowerBI" "SQL Server" "Python" "Tableau"]
                })
                (|> (zip { candidate_id skill })
                    (map (lambda { candidate_id skill } { candidate_id skill }))))"#,
            true,
        );
        assert_eq!(
            output,
            r#"[{ 123 "Python" } { 123 "Tableau" } { 123 "PostgreSQL" } { 234 "R" } { 234 "PowerBI" } { 234 "SQL Server" } { 345 "Python" } { 345 "Tableau" }]"#
        );
    }

    #[test]
    fn test_runtime_nested_letrec_inside_lambda_survives_optimized_capture_analysis() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let INPUT "12
14
1969
100756")
                (let parse
                    (lambda input (|> input (String->Vector '\n') (map Chars->Integer))))
                (let PARSED (parse INPUT))
                (let part1
                    (lambda input
                        (|> input (map (lambda x (- (/ x 3) 2))) (sum))))
                (let part2
                    (lambda input
                        (do
                            (let retry
                                (lambda x
                                    (do
                                        (letrec tail-call:retry!
                                            (lambda x out
                                                (do
                                                    (let result (- (/ x 3) 2))
                                                    (if (<= result 0)
                                                        out
                                                        (tail-call:retry!
                                                            result
                                                            (do (push! result out) out))))))
                                        (tail-call:retry! x []))))
                            (|> input (map retry) (map sum) (sum)))))
                [(part1 PARSED) (part2 PARSED)])"#,
            true,
        );
        assert_eq!(output, "[34241 51316]");
    }

    #[test]
    fn test_runtime_letmacro_expands_and_runs_through_normal_pipeline() {
        let output = run_program_output(
            r#"(do
                (letmacro inc1 (lambda x (qq (+ (uq x) 1))))
                (inc1 41))"#,
        );
        assert_eq!(output, "42");
    }

    #[test]
    fn test_library_macros_expand_library_defs_and_user_program() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let lib_ast = crate::parser::build_library(
            r#"(do
                    (letmacro inc1 (lambda x (qq (+ (uq x) 1))))
                    (let add2 (lambda x (inc1 (inc1 x)))))"#,
        )
        .expect("library source should parse without stripping macros");
        let lib_defs = crate::baked::ast_to_definitions(lib_ast, "test library")
            .expect("library defs should flatten");
        let expr = crate::parser::merge_std_and_program("(inc1 (add2 40))", lib_defs)
            .expect("library macro should expand in std defs and user program");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("expanded program should compile");
        assert_eq!(run_external_wat(&wat).expect("program should run"), "43");
    }

    #[test]
    fn test_baked_embedded_library_preserves_macros_for_user_program_merge() {
        let std_ast = crate::baked::load_ast();
        let mut lib_defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("embedded library should flatten to definitions");
        crate::externals::extend_with_builtin_host_externs(&mut lib_defs)
            .expect("builtin host externs should load");
        let expr = crate::parser::merge_std_and_program(
            "(do (let out []) (when true (set! 0 0 out)) out)",
            lib_defs,
        )
        .expect("user program should be able to use baked library macros");
        let rendered = expr.to_lisp();
        assert!(
            rendered.contains("(if true"),
            "when macro should expand through baked embedded library path, got: {}",
            rendered
        );
    }

    #[test]
    fn test_runtime_macroexpand_and_variadic_when_macro_work() {
        let expand_output = run_program_output(
            r#"(do
                (letmacro unless
                    ((cond) (qq (if (uq cond) nil nil)))
                    ((cond body) (qq (if (uq cond) nil (uq body))))
                    ((cond then else) (qq (if (uq cond) (uq else) (uq then)))))
                (letmacro when-not (lambda cond body (qq (unless (uq cond) (uq body)))))
                [
                    (macroexpand-1 (when-not false (+ 1 2)))
                    (macroexpand (when-not false (+ 1 2)))
                ])"#,
        );
        assert_eq!(
            expand_output,
            "[\"(unless false (+ 1 2))\" \"(if false nil (+ 1 2))\"]"
        );

        let when_output = run_program_output(
            r#"(do
                (letmacro when (lambda cond . body (qq (if (uq cond) (do (uqs body)) nil))))
                (when true (+ 1 2) (+ 3 4) nil))"#,
        );
        assert_eq!(when_output, "0");
    }

    #[test]
    fn test_runtime_letmacro_supports_compile_time_do_let_and_gensym() {
        let output = run_program_output(
            r#"(do
                (letmacro with-temp
                    (lambda expr body
                        (do
                            (let tmp (gensym))
                            (qq (do
                                    (let (uq tmp) (uq expr))
                                    ((uq body) (uq tmp)))))))
                (with-temp (+ 1 2) (lambda t (+ t 10))))"#,
        );
        assert_eq!(output, "13");
    }

    #[test]
    fn test_runtime_letstar_macro_supports_sequential_bindings_with_single_body_expr() {
        let output = run_program_output_with_std_and_opts(r#"(let* a 1 b (+ a 2) (+ a b))"#, true);
        assert_eq!(output, "4");
    }

    #[test]
    fn test_runtime_graph_find_cycles_returns_single_normalized_simple_cycle() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let from ["U002" "U003" "U001" "U004"])
                (let to   ["U003" "U001" "U002" "U001"])
                (let txs  ["T2" "T3" "T1" "T4"])
                (let ts   [2 3 1 4])
                (let cycles
                  (graph/find-cycles
                    [0 1 2 3]
                    from
                    to
                    (lambda (path next-i)
                      (> (get next-i ts) (get (at -1 path) ts)))
                    (lambda (path)
                      (>= (length path) 3))))
                (cons
                  (Integer->String (length cycles))
                  "|"
                  (join ">" (graph/path->nodes from to (get 0 cycles)))
                  "|"
                  (join "," (graph/project-path txs (get 0 cycles)))
                  "|"
                  (join ">" (graph/normalize-cycle ["U002" "U003" "U001" "U002"]))))"#,
            true,
        );
        assert_eq!(
            output.trim(),
            "1|U001>U002>U003>U001|T1,T2,T3|U001>U002>U003>U001"
        );
    }

    #[test]
    fn test_runtime_graph_find_cycles_increasing_time_supports_two_edge_cycle() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let from ["U005" "U006" "U005"])
                (let to   ["U006" "U005" "U003"])
                (let txs  ["T0007" "T0006" "T0018"])
                (let ts   [20 10 30])
                (let cycles
                  (graph/find-cycles/increasing-time
                    [0 1 2]
                    from
                    to
                    ts
                    2
                    100))
                (cons
                  (Integer->String (length cycles))
                  "|"
                  (join ">" (graph/path->nodes from to (get 0 cycles)))
                  "|"
                  (join "," (graph/project-path txs (get 0 cycles)))))"#,
            true,
        );
        assert_eq!(output.trim(), "1|U006>U005>U006|T0006,T0007");
    }

    #[test]
    fn test_runtime_graph_has_cycle_detects_presence_and_absence_of_directed_cycle() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let cyclic-from ["A" "B" "C"])
                (let cyclic-to   ["B" "C" "A"])
                (let acyclic-from ["A" "B" "C"])
                (let acyclic-to   ["B" "C" "D"])
                [
                  (graph/has-cycle? [0 1 2] cyclic-from cyclic-to)
                  (graph/has-cycle? [0 1 2] acyclic-from acyclic-to)
                ])"#,
            true,
        );
        assert_eq!(output.trim(), "[true false]");
    }

    #[test]
    fn test_runtime_floyd_cycle_detects_link_cycle_by_custom_next_and_eq() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let ids [1 2 3 4])
                (let refs [2 3 4 2])
                (let joined (zip { ids refs }))
                (floyd/cycle?
                  (lambda pair (get (- (snd pair) 1) joined))
                  (lambda (a b) (= (fst a) (fst b)))
                  (get 0 joined)
                  (length joined)))"#,
            true,
        );
        assert_eq!(output.trim(), "true");
    }

    #[test]
    fn test_runtime_cdr_tail_view_materializes_on_mutation_without_touching_source() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let xs [1 2 3 4 5])
                (let ys (cdr 2 xs))
                (set! 0 99 ys)
                { xs ys })"#,
            true,
        );
        assert_eq!(output, "{ [1 2 3 4 5] [99 4 5] }");
    }

    #[test]
    fn test_runtime_multiclause_unless_macro_expands_legacy_shapes_for_unit_bodies() {
        let output = run_program_output(
            r#"(do
                (letmacro unless
                    ((cond) (qq (if (uq cond) nil nil)))
                    ((cond body) (qq (if (uq cond) nil (uq body))))
                    ((cond then else) (qq (if (uq cond) (uq else) (uq then)))))
                [(unless false)
                 (unless false nil)
                 (unless false nil nil)])"#,
        );
        assert_eq!(output, "[nil nil nil]");
    }

    #[test]
    fn test_runtime_not_equal_alias_macros_expand_from_baked_library() {
        let output =
            run_program_output_with_std_and_opts(r#"[(!= 1 2) (!= 2 2) (<> 3 4) (<> 5 5)]"#, true);
        assert_eq!(output, "[true false true false]");
    }

    #[test]
    fn test_baked_cond_macro_expands_empty_to_nil_and_recurses() {
        let std_ast = crate::baked::load_ast();
        let mut lib_defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("embedded library should flatten to definitions");
        crate::externals::extend_with_builtin_host_externs(&mut lib_defs)
            .expect("builtin host externs should load");
        let expr =
            crate::parser::merge_std_and_program("[(cond) (cond false 1 true 2 3)]", lib_defs)
                .expect("cond macro should expand through baked library merge");
        let rendered = expr.to_lisp();
        assert!(
            rendered.contains("(if false 1 (if true 2 3))"),
            "cond macro should expand into nested ifs, got: {}",
            rendered
        );
        assert!(
            rendered.contains("(vector nil"),
            "empty cond should expand to nil, got: {}",
            rendered
        );
    }

    #[test]
    fn test_baked_multiplication_safety_predicate_refines_static_guard() {
        // This goes through the same baked-library merge as the CLI. In
        // particular, `*/safe?` uses `cond`, which must be expanded and then
        // contribute its ordinary Boolean proof to the static analyser.
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("embedded library should flatten to definitions");
        let expr = crate::parser::merge_std_and_program(
            "(let calc (lambda (a b) (if (*/safe? a b) (* a b) 0))) (calc 46341 46341)",
            defs,
        )
        .expect("program should merge with the bundled library");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("program should infer");
        let diagnostics = crate::static_analysis::analyze_user_program_diagnostics(&typed, 1);
        assert!(
            diagnostics.is_empty(),
            "the verified predicate should guard multiplication: {diagnostics:?}"
        );
    }

    #[test]
    fn test_runtime_cond_macro_runs_through_baked_library() {
        let output = run_program_output_with_std_and_opts(r#"(cond false 1 true 2 3)"#, true);
        assert_eq!(output, "2");
    }

    #[test]
    fn test_cons_builtin_works_as_higher_order_function_value() {
        let output =
            run_program_output_with_std_and_opts(r#"(reduce cons [] [[1 2] [3] [4 5]])"#, true);
        assert_eq!(output, "[1 2 3 4 5]");
    }

    #[test]
    fn test_vector_get_out_of_bounds_traps() {
        let err = run_program_error(
            r#"(do
                (let xs [ 1 2 3 4 ])
                [(get -1 xs) (get 4 xs) (get 10 xs)])"#,
        );
        assert!(
            err.contains("failed to run main module"),
            "expected runtime call error for out-of-bounds get, got: {}",
            err
        );
        assert!(
            err.contains("unreachable"),
            "expected unreachable trap for out-of-bounds get, got: {}",
            err
        );
    }

    #[test]
    fn test_int_overflow_wraps_by_default() {
        let output = run_program_output(r#"(+ 2147483647 1)"#);
        assert_eq!(output, "-2147483648");
    }

    #[test]
    fn test_public_safe_arithmetic_predicates_cover_int_and_dec_edges() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _int_overflow = ScopedEnvVar::set("QUE_INT_OVERFLOW_CHECK", "1");
        let _dec_overflow = ScopedEnvVar::set("QUE_DEC_OVERFLOW_CHECK", "1");
        let _div_zero = ScopedEnvVar::set("QUE_DIV_ZERO_CHECK", "1");
        let output = run_program_output_with_std_and_opts_unlocked(
            r#"[
              (+/safe? const/int/max-safe 0)
              (+/safe? const/int/max-safe 1)
              (+/safe? const/int/min-safe -1)
              (-/safe? const/int/min-safe 1)
              (-/safe? const/int/max-safe -1)
              (*/safe? const/int/max-safe 1)
              (*/safe? const/int/max-safe 2)
              (*/safe? const/int/min-safe -1)
              (/safe? const/int/min-safe -1)
              (/safe? 10 0)
              (%/safe? const/int/min-safe -1)
              (%/safe? 10 0)
              (+./safe? const/dec/max-safe 0.001)
              (-./safe? const/dec/min-safe 0.001)
              (*./safe? const/dec/max-safe 1.0)
              (*./safe? const/dec/max-safe 1.001)
              (*./safe? const/dec/min-safe -1.0)
              (/./safe? const/dec/max-safe 0.001)
              (/./safe? 1.0 0.001)
              (/./safe? const/dec/min-safe -1.0)
              (%./safe? 10.0 0.0)
              (%./safe? const/dec/min-safe -1.0)
            ]"#,
            true,
        );
        assert_eq!(
            output,
            "[true false false false false true false false false false true false false false true false false false true false false true]"
        );
        let bounds = run_program_output_with_std_and_opts_unlocked(
            "{ const/dec/min-safe const/dec/max-safe }",
            true,
        );
        assert_eq!(bounds, "{ -2147483.648 2147483.647 }");
    }

    #[test]
    fn test_alter_inline_rhs_matches_precompute_with_int_overflow_check() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _int_overflow = ScopedEnvVar::set("QUE_INT_OVERFLOW_CHECK", "1");
        let output = run_program_output_unlocked(
            r#"(do
                (let digits [1 2])
                (mut num-inline 0)
                (mut base-inline 10)
                (mut i-inline 0)
                (while (< i-inline 2) (do
                  (alter! num-inline (+ num-inline (* base-inline (get i-inline digits))))
                  (alter! base-inline (/ base-inline 10))
                  (alter! i-inline (+ i-inline 1))))
                (mut num-pre 0)
                (mut base-pre 10)
                (mut i-pre 0)
                (while (< i-pre 2) (do
                  (let term (* base-pre (get i-pre digits)))
                  (alter! num-pre (+ num-pre term))
                  (alter! base-pre (/ base-pre 10))
                  (alter! i-pre (+ i-pre 1))))
                [num-inline num-pre])"#,
        );
        assert_eq!(output, "[12 12]");
    }

    #[test]
    fn test_int_div_zero_traps_with_debug_guards() {
        let err = run_program_error_with_debug_guards(r#"(do (let id (lambda x x)) (/ 1 (id 0)))"#);
        assert!(
            err.contains("integer divide/modulo by zero"),
            "expected precise int divide-by-zero guard diagnostic, got: {}",
            err
        );
    }

    #[test]
    fn test_float_div_zero_traps_with_debug_guards() {
        let err = run_program_error_with_debug_guards(
            r#"(do (let f (lambda z (/. (Int->Dec 1) z))) (f (Int->Dec 0)))"#,
        );
        assert!(
            err.contains("dec divide by zero"),
            "expected precise dec divide-by-zero guard diagnostic, got: {}",
            err
        );
    }

    #[test]
    fn test_decimal_literal_scaling_and_basic_ops() {
        let output = run_program_output(
            r#"[ 3.14
                3.1425
                (+. 1.5 2.25)
                (*. 1.5 2.25)
                (/. 7.5 2.5) ]"#,
        );
        assert_eq!(output, "[3.14 3.142 3.75 3.375 3]");
    }

    #[test]
    fn test_decimal_literals_do_not_lose_precision_through_f32() {
        let source = r#"[1000000.001 1000000.002
            (+. 1000000.001 0.001)
            (*. 1.234 2.0)
            (/. 7.5 2.5)]"#;
        let unoptimized = run_program_output_with_std_and_opts(source, false);
        let optimized = run_program_output_with_std_and_opts(source, true);
        assert_eq!(unoptimized, "[1000000.001 1000000.002 1000000.002 2.468 3]");
        assert_eq!(optimized, unoptimized);
    }

    #[test]
    fn test_decimal_literal_outside_scaled_i32_range_is_rejected() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _scale = ScopedEnvVar::set("QUE_DECIMAL_SCALE", "1000");

        let minimum = crate::parser::build("-2147483.648").expect("minimum Dec should parse");
        crate::wat::compile_program_to_wat(&minimum).expect("minimum Dec should compile");

        let too_large = crate::parser::build("2147483.648").expect("literal should parse exactly");
        let error = crate::wat::compile_program_to_wat(&too_large)
            .expect_err("out-of-range Dec must not silently wrap");
        assert!(
            error.contains("outside the range supported at scale 1000"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn test_decimal_int_conversions() {
        let output = run_program_output(
            r#"(do
                (let a (Dec->Int 3.99))
                (let b (Int->Dec 7))
                (tuple a b))"#,
        );
        assert_eq!(output, "{ 3 7 }");
    }

    #[test]
    fn test_decimal_scale_env_changes_literal_quantization_and_display() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _scale = ScopedEnvVar::set("QUE_DECIMAL_SCALE", "100");
        let output = run_program_output_unlocked(r#"[ 3.141 3.146 (+. 1.11 2.22) ]"#);
        assert_eq!(output, "[3.14 3.15 3.33]");
    }

    #[test]
    fn test_int_to_dec_overflow_traps_with_debug_guards() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _scale = ScopedEnvVar::set("QUE_DECIMAL_SCALE", "100000");
        let _dec_overflow = ScopedEnvVar::set("QUE_DEC_OVERFLOW_CHECK", "1");
        let err = run_program_error_unlocked(r#"(Int->Dec 48000)"#);
        assert!(
            err.contains("dec overflow"),
            "expected precise Int->Dec overflow guard diagnostic, got: {}",
            err
        );
    }

    #[test]
    fn test_string_to_dec_overflow_traps_with_debug_guards() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _scale = ScopedEnvVar::set("QUE_DECIMAL_SCALE", "100000");
        let _dec_overflow = ScopedEnvVar::set("QUE_DEC_OVERFLOW_CHECK", "1");
        let err = run_program_error_with_std_unlocked(r#"(String->Dec "48000.00")"#, true);
        assert!(
            err.contains("dec overflow"),
            "expected precise String->Dec overflow guard diagnostic, got: {}",
            err
        );
    }

    #[test]
    fn test_loop_condition_runtime_produces_expected_sequence() {
        let output = run_program_output(
            r#"(do
                (let xs [])
                (let i [0])
                (while (< (get 0 i) 10) (do (push! (get 0 i) xs) (set! 0 (+ (get 0 i) 1) i)))
                xs)"#,
        );
        assert_eq!(output, "[0 1 2 3 4 5 6 7 8 9]");
    }

    #[test]
    fn test_regression_graph_build_two_calls_preserves_first_result() {
        let output = run_program_output_with_std_and_opts(
            r#"(let build-graph (lambda n edges source destination (do
  (let graph (map  (lambda _ []) (zeroes n)))
  (loop/in edge edges (do
    (let u (get 0 edge))
    (let v (get 1 edge))
    (push! v (get u graph))
    (push! u (get v graph))))
  graph)))

[(build-graph 3 [[ 0 1 ] [ 1 2 ] [ 2 0 ]] 0 2)
  (build-graph 6 [[ 0 1 ] [ 0 2 ] [ 3 5 ] [ 5 4 ] [ 4 3 ]] 0 5)]"#,
            true,
        );
        assert_eq!(
            output,
            "[[[1 2] [0 2] [1 0]] [[1 2] [0] [0] [5 4] [5 3] [3 4]]]"
        );
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_smoke() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(do
  (let z (|> (zip (pair (range 1 5) (map odd? (range 1 5))))
             (map (lambda t (tuple (+ (fst t) 1) (snd t))))
             (filter (lambda t (> (fst t) 2)))
             unzip))
  [(sum (fst z)) (length (snd z)) (|> (window 2 [1 2 3 4]) (map length) sum)])"#,
        )
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_smoke2() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(|>
  (range 1 10)
  (filter even?)
  (map square)
  (map/i (lambda x i { x i }))
  unzip
  zip
  (map (lambda { a b } (* a b)))
  sum)"#,
        )
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_smoke3() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(|> (range 1 (|> (range 1 20) (map (lambda x (+ x 1))) (find (lambda x (> x 15))))) (map odd?) (every? (Bool/eq? true)))"#,
        )
    }
    #[test]
    fn test_correctness_fusion_opt_equivalence_smoke4() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"
            (let a (|> (range 1 5) (map/i (lambda x i { x i }))))
(let b (map/i (lambda x i { x i }) [1 2 3 4 5]))
[a b]"#,
        )
    }

    #[test]
    fn test_correctness_nested_managed_pipeline_inside_fused_map_sum() {
        let source = r#"
            (let rows
              [{["aaaaa" "bbb" "z" "y" "x"] 123 "abxyz"}
               {["a" "b" "c" "d" "e" "f" "g" "h"] 987 "abcde"}
               {["not" "a" "real" "room"] 404 "oarel"}
               {["totally" "real" "room"] 200 "decoy"}])
            (|> rows
              (map (lambda ({ letters id checksum })
                (let ordered
                  (|> letters
                      flat
                      (map box)
                      Table/count
                      Table/entries
                      (sort (lambda ({ a ac } { b bc })
                        (if (= ac bc) (String/lt? a b) (>= ac bc))))
                      (map (lambda ({ [letter] _ }) letter))))
                (if (match? (slice 0 (length checksum) ordered) checksum) id 0)))
              sum)
        "#;
        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true).trim(),
            "1514"
        );
    }

    #[test]
    fn test_runtime_pipe_can_use_single_arg_or_stage_as_partial() {
        let output = run_program_output_with_std_and_opts(r#"(|> false not (or false))"#, true);
        assert_eq!(output, "true");
    }

    #[test]
    fn test_runtime_pipe_can_use_single_arg_plus_stage_as_partial() {
        let output = run_program_output_with_std_and_opts(r#"(|> 10 (+ 1))"#, true);
        assert_eq!(output, "11");
    }

    #[test]
    fn test_oversaturated_returned_function_call_matches_explicit_apply() {
        let src = r#"(do
  (let make-adder (lambda x (lambda y (+ x y))))
  [
    (apply (make-adder 2) 3)
    (make-adder 2 3)
  ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(src);
        let output = run_program_output_with_std_and_opts(src, true);
        assert_eq!(output, "[5 5]");
    }

    #[test]
    fn test_mapcar_comp_works_with_nested_and_apply_call_forms() {
        let src = r#"(do
  (let mymap (lambda fn xs (if (= (length xs) 0) [] (do
    (let out [])
    (mut i 0)
    (while (< i (length xs)) (do
      (set! (length out) (fn (get i xs)) out)
      (alter! i (+ i 1))))
    out))))
  (let mapcar (lambda fn (comp (mymap (mymap fn)))))
  [
    ((mapcar square) [[1 2 3] [2 4 5 6] [3]])
    (apply (mapcar square) [[1 2 3] [2 4 5 6] [3]])
  ])"#;
        assert_std_program_output_matches_with_and_without_optimizer(src);
        let output = run_program_output_with_std_and_opts(src, true);
        assert_eq!(
            output,
            "[[[1 4 9] [4 16 25 36] [9]] [[1 4 9] [4 16 25 36] [9]]]"
        );
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_reduce_until_i() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(let two-sum-test (lambda nums target (snd (|> nums
            (filter (lambda x (< x 1000)))
            (filter/i (lambda x i (and (< x 100) (< i 10))))
            (map identity) (reduce/until/i (lambda { a out } b i (do
        (let check (Integer->String (- target b)))
        (if (Table/has? check a) (do
            (push! i out)  (push! (snd (get (Table/get check a))) out)))
        (let key (Integer->String b))
        (Table/set! key i a)
        { a out }))
        (lambda { _ out } _ _ (not-empty? out))
        { (Table/new) [] } )))))
[
    (two-sum-test [ 2 7 11 15 ] 9)
    (two-sum-test [3 2 4] 6)
    (two-sum-test [ 2 7 11 15 ] 9)
]"#,
        )
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_reduce_until() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(|> [1 2 3 4 5 6]
    (filter odd?)
    (map (lambda x (* x 2)))
    (reduce/until
        (lambda a x (+ a x))
        (lambda a x (> (+ a x) 7))
        0))"#,
        )
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_template() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(|> (range 1 10) (map (lambda x (+ x 1))) (filter (lambda x (> x 3))) (reduce + 0))"#,
        );
    }

    #[test]
    fn test_correctness_fusion_opt_equivalence_template6() {
        assert_std_program_output_matches_with_and_without_optimizer(
            r#"(|> (range 1 10) (map (lambda x (+ x 1))) (window 3) (map sum) (filter even?) sum)"#,
        );
    }

    #[test]
    fn test_regression_loop_callback_discard_does_not_overrelease_borrowed_result() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let sort-array-by-parity2 (lambda nums (do
                  (let odd [])
                  (let even [])
                  (let out [])
                  (loop/range/exclusive i 0 (length nums) (push! (get i nums) (if (= (% i 2) 0) even odd)))
                  (loop/range/exclusive j 0 (length even) (do (push! (get j even) out) (push! (get j odd) out)))
                  out)))
                [(sort-array-by-parity2 [4 2 5 7])
                 (sort-array-by-parity2 [2 3])
                 (sort-array-by-parity2 [4 3])])"#,
            true,
        );
        assert_eq!(output, "[[4 2 5 7] [2 3] [4 3]]");
    }

    #[test]
    fn test_regression_std_vector_for_isolated_behavior() {
        let output = run_program_output_with_std_and_opts(
            r#"(let out [])
(loop/in x [1 2 3 4] (set! (length out) (* x 2) out))
out"#,
            true,
        );
        assert_eq!(output, "[2 4 6 8]");
    }

    fn infer_typed(input: &str) -> crate::infer::TypedExpression {
        let exprs = crate::parser::parse(input).expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("input should infer");
        typed
    }

    fn infer_typed_built(input: &str) -> crate::infer::TypedExpression {
        let expr = crate::parser::build(input).expect("input should build");
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("input should infer");
        typed
    }

    #[test]
    fn test_empty_char_literal_builds_to_char_zero() {
        let expr = crate::parser::build("''").expect("empty char literal should build");
        assert_eq!(expr.to_lisp(), "(do (char 0))");
    }

    #[test]
    fn test_empty_char_literal_infers_as_char() {
        let expr = crate::parser::build("''").expect("empty char literal should build");
        let (typ, _) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("empty char literal should infer");
        assert_eq!(typ.to_string(), "Char");
    }

    #[test]
    fn test_char_literal_supports_common_escapes() {
        let expr = crate::parser::build(r#"'\n' '\r' '\t' '\0' '\\' '\'' '\"'"#)
            .expect("escaped character literals should build");
        assert_eq!(
            expr.to_lisp(),
            "(do (char 10) (char 13) (char 9) (char 0) (char 92) (char 39) (char 34))"
        );
    }

    #[test]
    fn test_char_literal_rejects_unknown_escape() {
        let error = crate::parser::build(r#"'\x'"#)
            .expect_err("unknown character escapes should be rejected");
        assert!(error.contains("Unknown character escape: \\x"), "{error}");
    }

    #[test]
    fn test_string_literal_supports_escaped_quotes() {
        let expr = crate::parser::build(r#""[1,{\"c\":\"red\",\"b\":2},3]""#)
            .expect("escaped quote string literal should build");
        assert_eq!(
            expr.to_lisp(),
            "(do (string 91 49 44 123 34 99 34 58 34 114 101 100 34 44 34 98 34 58 50 125 44 51 93))"
        );
    }

    #[test]
    fn test_string_literal_supports_common_escapes() {
        let expr =
            crate::parser::build(r#""a\nb\tc\\d""#).expect("escaped string literal should build");
        assert_eq!(expr.to_lisp(), "(do (string 97 10 98 9 99 92 100))");
    }

    #[test]
    fn test_typed_optimization_constant_folds_nested_int_ops() {
        let typed = infer_typed("(+ 2 (* 3 4))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "14");
    }

    #[test]
    fn test_typed_optimization_propagates_direct_recursive_scalar_base_case() {
        let source = r#"(do
(letrec fibonacci (lambda n
  (if (< n 2)
      n
      (+ (fibonacci (- n 1))
         (fibonacci (- n 2))))))
(fibonacci 10))"#;
        let typed = infer_typed(source);
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("__basecase_arg_"),
            "a direct recursive scalar call should receive an inlined base-case guard, got: {optimized_lisp}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "55",
            "base-case propagation must preserve recursive program output"
        );
    }

    #[test]
    fn test_typed_optimization_does_not_propagate_base_case_using_global_state() {
        let typed = infer_typed(
            r#"(do
(let limit 2)
(letrec fibonacci (lambda n
  (if (< n limit)
      n
      (+ (fibonacci (- n 1))
         (fibonacci (- n 2))))))
(fibonacci 10))"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert!(
            !optimized.expr.to_lisp().contains("__basecase_arg_"),
            "base-case propagation must not duplicate a guard that reads a non-parameter binding"
        );
    }

    #[test]
    fn test_typed_optimization_constant_folds_if_branch() {
        let typed = infer_typed("(if true (+ 1 2) (+ 100 200))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "3");
    }

    #[test]
    fn test_typed_optimization_if_with_same_branches_drops_pure_condition() {
        let typed = infer_typed("(if (= 1 1) (+ 1 2) (+ 1 2))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "3");
    }

    #[test]
    fn test_typed_optimization_if_with_same_branches_keeps_impure_condition_eval() {
        let typed = infer_typed("(if (do (print! (vector)) true) 1 1)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(print! (vector))"),
            "impure condition should still be evaluated, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("(if "),
            "if with equal branches should rewrite away, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_keeps_div_by_zero_unfolded() {
        let typed = infer_typed("(/ 4 0)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(/ 4 0)");
    }

    #[test]
    fn test_typed_optimization_simplifies_add_zero_identity() {
        let typed = infer_typed("(lambda x (+ x 0))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(lambda x x)");
    }

    #[test]
    fn test_typed_optimization_simplifies_mul_one_identity() {
        let typed = infer_typed("(lambda x (* 1 x))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(lambda x x)");
    }

    #[test]
    fn test_typed_optimization_do_cleanup_drops_non_last_literals_and_collapses() {
        let typed = infer_typed("(do 1 2 (+ 3 4))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "7");
    }

    #[test]
    fn test_typed_optimization_do_cleanup_keeps_non_literal_middle_expr() {
        let typed = infer_typed("(lambda x (do 1 x 2))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(lambda x (do x 2))");
    }

    #[test]
    fn test_typed_optimization_do_cleanup_drops_safe_pure_call_statement() {
        let typed = infer_typed("(do (= 1 1) 7)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "7");
    }

    #[test]
    fn test_typed_optimization_drops_unused_pure_let_inside_lambda_body() {
        let typed = infer_typed(
            "(let fn (lambda (do (let x (+ (+ (+ 1 2) 3) 5)) (let y (* 56 2)) (* x (/ 132 2)))))",
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(let fn (lambda 726))");
    }

    #[test]
    fn test_typed_optimization_do_cleanup_keeps_impure_call_statement() {
        let typed = infer_typed("(do (print! (vector)) 7)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(print! (vector))"),
            "impure call statement should not be dropped, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_and_rhs_true_reduces_to_lhs() {
        let typed = infer_typed("(lambda x (and x true))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(lambda x x)");
    }

    #[test]
    fn test_typed_optimization_or_rhs_false_reduces_to_lhs() {
        let typed = infer_typed("(lambda x (or x false))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(lambda x x)");
    }

    #[test]
    fn test_typed_optimization_and_rhs_false_keeps_impure_lhs_eval() {
        let typed = infer_typed("(and (do (print! (vector)) true) false)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(print! (vector))"),
            "impure lhs should still be evaluated, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.ends_with(" false)"),
            "expected constant false result after evaluation, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_or_rhs_true_keeps_impure_lhs_eval() {
        let typed = infer_typed("(or (do (print! (vector)) false) true)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(print! (vector))"),
            "impure lhs should still be evaluated, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.ends_with(" true)"),
            "expected constant true result after evaluation, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_inline_avoids_duplicate_vector_eval() {
        let typed =
            infer_typed("(do (let f (lambda x (+ (get 0 x) (get 0 x)))) (f (vector 1 2 3)))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(f "),
            "expected direct call to be inlined, got: {}",
            optimized_lisp
        );
        assert_eq!(
            optimized_lisp.matches("(vector 1 2 3)").count(),
            1,
            "inlining should evaluate vector argument once, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.matches("(get 0 __inline_arg_").count() >= 2,
            "inlined body should reuse temp arg binding, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_inline_skips_large_lambda_body() {
        let mut body = "x".to_string();
        for i in 1..180 {
            body = format!("(+ {} {})", body, i);
        }
        let source = format!("(do (let f (lambda x {})) (f 1))", body);
        let typed = infer_typed(&source);
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("(f 1)"),
            "large lambda body should not inline, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("__inline_arg_"),
            "no temp vars should be introduced when inlining is skipped, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_inline_fixpoint_inlines_let_rhs_calls() {
        let typed = infer_typed(
            "(do (let add (lambda a b (+ a b))) (let sub (lambda a b (- a b))) (sub (add 1323 22) (add 4222 122)))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(sub "),
            "expected sub call to be inlined, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("(add "),
            "expected add calls in temp let RHS to be inlined, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("__inline_arg_"),
            "single-use inline temp lets should be eliminated, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_post_inline_constant_folds_to_single_literal() {
        let typed = infer_typed(
            "(do (let add (lambda a b (+ a b))) (let sub (lambda a b (- a b))) (sub (add 1323 22) (add 4222 122)))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert_eq!(optimized_lisp, "-2999");
    }

    #[test]
    fn test_typed_optimization_nested_calls_fold_after_inline() {
        let typed = infer_typed(
            "(do (let add (lambda a b (+ a b))) (let sub (lambda a b (- a b))) (* (sub (add 1323 22) (add 4222 122)) 25))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert_eq!(optimized_lisp, "-74975");
    }

    #[test]
    fn test_typed_optimization_nested_inline_skips_managed_vector_args() {
        let typed = infer_typed("(do (let f (lambda xs (length xs))) (+ (f (vector 1 2 3)) 1))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("(f (vector 1 2 3))"),
            "nested no-temp inline should skip managed vector args, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_small_scalar_helper_skips_managed_allocating_body() {
        let typed = infer_typed(
            "(do (let f (lambda x (do (let xs (vector x x)) (get 0 xs)))) (let g (lambda n (f n))) (g 7))",
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("(f "),
            "scalar helper with managed allocation should stay callable, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_inlines_small_scalar_helper_into_later_lambda_body() {
        let typed = infer_typed_built(
            r#"(do
                (let idx (lambda size x y (+ x (* y size))))
                (let read-at (lambda board size x y (get (idx size x y) board)))
                (read-at [1 2 3 4] 2 1 1))"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(idx size x y)"),
            "small scalar helper should inline through later lambda body, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(get (+ x (* y size)) board)"),
            "small scalar helper should inline as scalar expression, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_inlines_branchy_vector_read_scalar_helper() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _inline_cost = ScopedEnvVar::set("QUE_SMALL_SCALAR_INLINE_COST", "64");
        let typed = infer_typed_built(
            r#"(do
                (let line-score
                  (lambda board a b c
                    (do
                      (let v (get a board))
                      (if (= v 0)
                        0
                        (if (and (= v (get b board)) (= v (get c board)))
                          v
                          0)))))
                (let winner
                  (lambda board
                    (do
                      (let w0 (line-score board 0 1 2))
                      (if (not (= w0 0)) w0 0))))
                (winner [1 1 1 0 0 0 0 0 0]))"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(line-score board 0 1 2)"),
            "branchy scalar helper with vector reads should inline, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(let "),
            "inlined helper should preserve/rename local let safely, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_eliminates_single_use_literal_let_binding() {
        let typed = infer_typed("(do (let res -74975) res)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "-74975");
    }

    #[test]
    fn test_typed_optimization_canonicalizes_push_to_set_append() {
        let typed = infer_typed_built("(do (let xs []) (push! 1 xs) xs)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(set! (length xs) 1 xs)"),
            "push! should canonicalize to append-at-length set!, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("(push! 1 xs)"),
            "optimized lisp should not keep direct push!, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_scalar_replaces_local_tuple_projections() {
        let typed = infer_typed("(do (let p (tuple 10 32)) (+ (fst p) (snd p)))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "42");
    }

    #[test]
    fn test_typed_optimization_scalar_replaces_nested_do_tuple_alias_projections() {
        let typed = infer_typed(
            r#"(do
                (let pair (tuple 10 32))
                (do
                  (let alias pair)
                  (+ (fst alias) (snd alias))))"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("tuple"),
            "nested do tuple alias projections should not keep tuple allocation, got: {}",
            optimized_lisp
        );
        assert_eq!(optimized_lisp, "42");
    }

    #[test]
    fn test_wat_tuple_sroa_handles_do_rhs_tuple_bindings() {
        let expr = crate::parser::build(
            r#"(do
                (let pair-scale (lambda x k
                  (do
                    (let {a b} x)
                    {(* a k) (* b k)})))
                (let pair-add (lambda x y
                  (do
                    (let {a b} x)
                    (let {c d} y)
                    {(+ a c) (+ b d)})))
                (let use-pair (lambda n
                  (do
                    (let base {1 2})
                    (let scaled (pair-scale base n))
                    (let added (pair-add scaled base))
                    (let {x y} added)
                    (+ x y))))
                (use-pair 10))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let use_pair_start = wat
            .find("(func $v_use_dash_pair")
            .expect("use-pair should exist");
        let use_pair_wat = &wat[use_pair_start..];

        assert!(
            !use_pair_wat.contains("call $tuple_new")
                && !use_pair_wat.contains("call $tuple_fst")
                && !use_pair_wat.contains("call $tuple_snd"),
            "tuple SROA should eliminate do-RHS tuple materialization, got:\n{}",
            use_pair_wat
        );
    }

    #[test]
    fn test_wat_inlines_local_mutate_scalar_helper() {
        let expr = crate::parser::build(
            r#"(do
                (let sum3
                  (lambda a b c
                    (do
                      (mut acc 0)
                      (alter! acc (+ acc a))
                      (alter! acc (+ acc b))
                      (alter! acc (+ acc c))
                      acc)))
                (let use-sum
                  (lambda x
                    (+ (sum3 x (+ x 1) (+ x 2)) 10)))
                (use-sum 5))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");

        assert!(
            !wat.contains("call $v_sum3"),
            "local-mutate scalar helper should inline into caller, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_runtime_inlined_local_mutate_helper_alpha_renames_bindings() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _inline_budget = ScopedEnvVar::set("QUE_SMALL_SCALAR_INLINE_COST", "512");
        let output = run_program_output_unlocked(
            r#"(do
                (let bump
                  (lambda a
                    (do
                      (mut z a)
                      (alter! z (+ z 1))
                      z)))
                (let use-bump
                  (lambda a
                    (do
                      (mut z 100)
                      (+ (bump a) z))))
                (use-bump 5))"#,
        );

        assert_eq!(output.trim(), "106");
    }

    #[test]
    fn test_runtime_single_use_let_not_inlined_across_mutated_dependency() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _inline_budget = ScopedEnvVar::set("QUE_SMALL_SCALAR_INLINE_COST", "512");
        let output = run_program_output_unlocked(
            r#"(do
                (let gcd
                  (lambda (a b)
                    (do
                      (mut x a)
                      (mut y b)
                      (while (> y 0)
                        (do
                          (let r (% x y))
                          (alter! x y)
                          (alter! y r)))
                      x)))
                (gcd 4 3))"#,
        );

        assert_eq!(output.trim(), "1");
    }

    #[test]
    fn test_wat_inlines_small_scalar_helper_with_tiny_pure_repeated_arg() {
        let expr = crate::parser::build(
            r#"(do
                (let wrap1
                  (lambda v n
                    (if (< v 0)
                      (+ v n)
                      (if (>= v n) (- v n) v))))
                (let use-wrap
                  (lambda x dx
                    (wrap1 (+ x dx) 96)))
                (use-wrap 95 1))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");

        assert!(
            !wat.contains("call $v_wrap1"),
            "tiny pure repeated args should be duplicated instead of blocking inlining, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_unrolls_small_constant_loop_under_opt() {
        let typed = infer_typed(
            r#"(do
                (mut acc 0)
                (mut i -1)
                (while (<= i 1)
                  (do
                    (alter! acc (+ acc i))
                    (alter! i (+ i 1))))
                acc)"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("while"),
            "small constant loop should unroll away its loop form, got:\n{}",
            optimized_lisp
        );
    }

    #[test]
    fn test_wat_unroll_keeps_loop_when_index_used_afterward() {
        let typed = infer_typed(
            r#"(do
                (mut acc 0)
                (mut i -1)
                (while (<= i 1)
                  (do
                    (alter! acc (+ acc i))
                    (alter! i (+ i 1))))
                (+ acc i))"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("while"),
            "loop index used after loop must preserve the loop, got:\n{}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_lowers_new_board_style_builder_to_zeroed_scalar_vector() {
        let typed = infer_typed(
            r#"((lambda size
                  (do
                    (let board (vector))
                    (mut i 0)
                    (while (< i (* size size))
                      (do
                        (set! (length board) 0 board)
                        (alter! i (+ i 1))))
                    board))
                5)"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(__vec_new_zeroed_i32 25)");
    }

    #[test]
    fn test_typed_optimization_lowers_invariant_scalar_builder_to_filled_vector() {
        let typed = infer_typed(
            r#"((lambda n value
                  (do
                    (let xs (vector))
                    (mut i 0)
                    (while (< i n)
                      (do
                        (set! (length xs) value xs)
                        (alter! i (+ i 1))))
                    xs))
                5 7)"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(__vec_new_filled_i32 5 7)");
    }

    #[test]
    fn test_wat_specializes_polymorphic_scalar_fill_helper_after_direct_calls() {
        let source = r#"
(let fill
  (lambda n value
    (do
      (let xs [])
      (mut i 0)
      (while (< i n)
        (do
          (set! i value xs)
          (alter! i (+ i 1))))
      xs)))
{(fill 4 7) (fill 3 2)}
"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, false),
            "{ [7 7 7 7] [2 2 2] }"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "{ [7 7 7 7] [2 2 2] }"
        );

        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        assert!(
            wat.contains("call $vec_new_filled_i32"),
            "specialized scalar helper should use the bulk filled constructor, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_typed_optimization_lowers_counted_scalar_builder_to_uninit_store_loop() {
        let typed = infer_typed(
            r#"((lambda n
                  (do
                    (let xs (vector))
                    (mut i 0)
                    (while (< i n)
                      (do
                        (set! (length xs) (+ i 1) xs)
                        (alter! i (+ i 1))))
                    xs))
                5)"#,
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            optimized_lisp.contains("(__vec_new_uninit_i32 5)"),
            "expected exact-size scalar allocation rewrite, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(__vec_store_i32 xs i (+ i 1))"),
            "expected counted scalar store rewrite, got: {}",
            optimized_lisp
        );
        assert!(
            !optimized_lisp.contains("(set! xs (length xs)"),
            "expected append-style scalar builder to be removed, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_function_scalar_builder_keeps_output_pointer_while_compiling_indexed_value() {
        // The exact-size scalar-builder optimization uses temporary locals for
        // its output pointer and store address.  Its value expression may
        // itself need compiler scratch locals, as `(get i xs)` does here.
        // Those two sets of temporaries must never overlap.
        let source = r#"(do
            (let take-n
              (lambda n xs
                (do
                  (let out [])
                  (mut i 0)
                  (while (< i n)
                    (push! (get i xs) out)
                    (++ i))
                  out)))
            (take-n 2 [1 2 3]))"#;

        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(run_program_output_with_std_and_opts(source, true), "[1 2]");
    }

    #[test]
    fn test_range_empty_and_reversed_intervals_are_empty() {
        let source = r#"[(length (range 5 4))
                         (length (range/exclusive 5 5))
                         (length (range/exclusive 5 4))
                         (length (range 0 -1))
                         (length (range/exclusive 0 0))]"#;

        assert_std_program_output_matches_with_and_without_optimizer(source);
        assert_eq!(
            run_program_output_with_std_and_opts(source, true),
            "[0 0 0 0 0]"
        );
    }

    #[test]
    fn test_typed_optimization_lowers_non_escaping_local_variable_cell_to_mut_local() {
        let typed = infer_typed_built(
            "(do (let box (lambda value [value])) (let x (box 0)) (set! 0 1 x) (get 0 x))",
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let lisp = optimized.expr.to_lisp();
        assert!(
            lisp.contains("(mut x 0)"),
            "expected local cell to lower to mut, got: {}",
            lisp
        );
        assert!(
            lisp.contains("(alter! x 1)"),
            "expected cell set to lower to alter!, got: {}",
            lisp
        );
        assert!(
            !lisp.contains("(get x)"),
            "expected cell get to lower to bare local read, got: {}",
            lisp
        );
    }

    #[test]
    fn test_typed_optimization_keeps_local_variable_cell_when_lambda_would_capture_it() {
        let typed = infer_typed_built(
            "(do (let box (lambda value [value])) (let x (box 0)) (let f (lambda () (get 0 x))) f)",
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let lisp = optimized.expr.to_lisp();
        assert!(
            lisp.contains("(let x (box 0))"),
            "expected captured local cell to stay boxed, got: {}",
            lisp
        );
    }

    #[test]
    fn test_typed_optimization_keeps_tuple_when_used_as_value() {
        let typed = infer_typed("(do (let p (tuple 10 32)) p)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "(do (let p (tuple 10 32)) p)");
    }

    #[test]
    fn test_infer_impure_function_does_not_require_bang_suffix() {
        let exprs =
            crate::parser::parse("(let fn (lambda xs (set! 0 1 xs)))").expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_bang_suffix_is_allowed_on_pure_function() {
        let exprs =
            crate::parser::parse("(let f! (lambda x (+ x 1)))").expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_bool_returning_function_does_not_require_question_suffix() {
        let exprs = crate::parser::parse("(let even (lambda x (= (% x 2) 0)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_question_suffix_is_allowed_on_non_bool_function() {
        let exprs = crate::parser::parse("(let count? (lambda xs (length xs)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_bool_predicate_and_impure_bang_contracts_pass() {
        let exprs = crate::parser::parse(
            "(do
                (let even? (lambda x (= (% x 2) 0)))
                (let put! (lambda x xs (set! 0 x xs)))
                (even? 2))",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "valid ?/! contracts should pass, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_nested_impure_function_does_not_require_bang_suffix() {
        let exprs = crate::parser::parse(
            "(let search?! (lambda x (do
                (let cell (vector 0))
                (letrec bs (lambda n cell (if (= n 0) true (do (set! 0 n cell) (bs (- n 1) cell)))))
                (bs x cell))))",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_nested_impure_bool_function_does_not_require_question_suffix() {
        let exprs = crate::parser::parse(
            "(let search?! (lambda x (do
                (let cell (vector 0))
                (letrec bs! (lambda n cell (if (= n 0) true (do (set! 0 n cell) (bs! (- n 1) cell)))))
                (bs! x cell))))",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_direct_lambda_body_letrec_allows_plain_name() {
        let expr = crate::parser::build(
            "(let search (lambda (target xs)
                (letrec bs (lambda (left right)
                    (if (> left right) false (= target (get left xs)))))))",
        )
        .expect("input should build");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_generalizes_nonexpansive_letrec_after_solving_its_body() {
        let expr = crate::parser::build(
            "(do
                (letrec f (lambda (b x) (if b x (f true x))))
                {(f true 7) (f false true)})",
        )
        .expect("input should build");
        let (typ, _) = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("a completed recursive identity should be generalized");
        assert_eq!(typ.to_string(), "{Int Bool}");
    }

    #[test]
    fn test_infer_rejects_recursive_function_with_inconsistent_result_shape() {
        let err = crate::parser::build(
            r#"(letrec gray
                  (lambda (n)
                    (if (= n 1)
                        ["0" "1"]
                        (cons (car (gray (- n 1)))
                              (car (cdr (gray (- n 1))))))))
               (gray 1)"#,
        )
        .and_then(|expr| {
            crate::infer::infer_with_builtins_typed(
                &expr,
                crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
            )
            .map(|_| expr)
        })
        .expect_err("incompatible recursive result shapes must be rejected");
        assert!(
            err.contains("Cannot unify")
                || err.contains("Type mismatch")
                || err.contains("Occurs check failed"),
            "unexpected recursive result mismatch error: {}",
            err
        );
    }

    #[test]
    fn test_infer_nested_impure_bool_function_accepts_combined_suffix() {
        let exprs = crate::parser::parse(
            "(let search?! (lambda x (do
                (let cell (vector 0))
                (letrec bs?! (lambda n cell (if (= n 0) true (do (set! 0 n cell) (bs?! (- n 1) cell)))))
                (bs?! x cell))))",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "valid nested ?/! contracts should pass, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_io_effect_from_composed_function_propagates_to_outer_function() {
        let source = r#"(do
            (extern env log println! (Int -> ()))
            (let log/int! (comp println!))
            (let search (lambda n (do
              (letrec bs! (lambda i
                (if (= i 0) 0 (do (log/int! i) (bs! (- i 1))))))
              (bs! n)))))"#;
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program(source, defs)
            .expect("input should build with bundled macros");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_io_effect_from_composed_function_propagates_to_nested_letrec() {
        let source = r#"(do
            (extern env log println! (Int -> ()))
            (let log/int! (comp println!))
            (let search! (lambda n (do
              (letrec bs (lambda i
                (if (= i 0) 0 (do (log/int! i) (bs (- i 1))))))
              (bs n)))))"#;
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program(source, defs)
            .expect("input should build with bundled macros");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_impure_function_alias_does_not_require_bang_suffix() {
        let exprs = crate::parser::parse(
            "(do (let reverse! (lambda xs (set! 0 1 xs))) (let reverse reverse!) reverse)",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_impure_wrapper_call_does_not_require_bang_suffix() {
        let exprs = crate::parser
            ::parse(
                "(do (let reverse! (lambda xs (set! 0 1 xs))) (let wrap (lambda xs (reverse! xs))) wrap)"
            )
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_partial_application_of_impure_function_does_not_require_bang_suffix() {
        let exprs = crate::parser::parse(
            "(do (let fn! (lambda a b (do (set! a 0 b) a))) (let f2 (lambda xs (fn! xs))) f2)",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "partial application of impure function should stay pure until saturated, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_partial_application_alias_of_impure_function_stays_equivalent() {
        let exprs = crate::parser
            ::parse(
                "(do (let fn! (lambda a b (do (set! 0 a b) a))) (let f2 (lambda xs (do (let c xs) (fn! c)))) f2)"
            )
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "aliasing the argument should not change partial-application impurity, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_saturated_alias_call_does_not_require_bang_suffix() {
        let exprs = crate::parser
            ::parse(
                "(do (let fn! (lambda a b (do (set! 0 a b) a))) (let f2 (lambda xs (do (let c xs) (fn! 2 c)))) f2)"
            )
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_impure_function_non_unit_return_allowed_by_default() {
        let exprs = crate::parser::parse("(let append-ten! (lambda xs (do (set! 0 1 xs) xs)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "non-unit impure return should be allowed by default, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_impure_hyphenated_function_does_not_require_bang_suffix() {
        let exprs = crate::parser::parse("(let append-ten (lambda xs (set! (length xs) 10 xs)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_infer_impure_function_mutation_target_must_be_final_param() {
        let exprs = crate::parser::parse("(let set-middle! (lambda a b c (set! 0 1 b)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        let err = inferred.expect_err("impure function mutating middle param should fail");
        assert!(
            err.contains("must mutate its final parameter"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_loop_in_pop_val_rejects_mutating_second_parameter_without_bang_suffix() {
        let source = r#"(let rev (lambda (xs u)
  (let out [])
  (loop/in x xs (push! (pop-val! xs) out))
  out))
(rev [1 2 3] [])"#;
        let std_ast = crate::baked::load_ast();
        let crate::parser::Expression::Apply(items) = std_ast else {
            panic!("std ast should be (do ...)");
        };
        let program = crate::parser::merge_std_and_program(source, items[1..].to_vec())
            .expect("program + std should merge");
        let err = crate::wat::compile_program_to_wat_with_opts(&program, true)
            .expect_err("mutation of argument 2 must be rejected");

        assert!(
            err.contains("must mutate its final parameter (argument 2)")
                && err.contains("argument 1"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_infer_impure_function_mutation_target_inside_block_must_be_final_param() {
        let expr = crate::parser::build(
            "(do
                (let extend-env! (lambda env pair
                  (do (set! (length env) pair env) env)))
                (letrec prove-tautology? (lambda expr vars env
                  (if (= (length vars) 0)
                      true
                      (block
                        (let current-var (car vars))
                        (let next-env (extend-env! env (tuple current-var true)))
                        (prove-tautology? expr (cdr vars) next-env))))))",
        )
        .expect("input should build");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        let err = inferred.expect_err("block should not hide mutation of a non-final parameter");
        assert!(
            err.contains("must mutate its final parameter"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_infer_impure_function_mutating_final_param_is_allowed() {
        let exprs = crate::parser::parse("(let sort! (lambda fn xs (set! 0 1 xs)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "impure function mutating its final argument should be allowed, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_impure_function_mutating_non_final_param_is_rejected() {
        let exprs = crate::parser::parse("(let sort! (lambda xs fn (set! 0 1 xs)))")
            .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        let err = inferred.expect_err("impure function mutating a non-final parameter should fail");
        assert!(
            err.contains("must mutate its final parameter"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_infer_io_only_bang_function_does_not_need_mutated_final_param() {
        let exprs = crate::parser::parse(
            r#"(do
                (extern env log log! (Int -> ()))
                (let hanoi-move! (lambda x y (log! x)))
                (letrec hanoi! (lambda n a b c
                  (if (= n 1)
                      (hanoi-move! a c)
                      (do
                        (hanoi! (- n 1) a c b)
                        (hanoi-move! a c)
                        (hanoi! (- n 1) b a c)))))
                1)"#,
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "io-only ! functions should not require mutating arg1, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_impure_nested_mutation_target_rooted_in_final_param_is_allowed() {
        let exprs = crate::parser::parse(
            "(let vector/three-d/set! (lambda y x value matrix (do (set! x value (get y matrix)) 0)))",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "nested target rooted in final param should be allowed, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_infer_impure_operator_aliases_and_set_are_exempt_from_bang_suffix() {
        let exprs = crate::parser::parse(
            "(do
                    (let update-set! (lambda x vrbl (set! 0 x vrbl)))
                    (let boolean-set! (lambda x vrbl (set! 0 x vrbl)))
                    1)",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "set aliases ending with ! should stay exempt from ! suffix, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_runtime_reclaimed_operatorish_names_compile_as_normal_bindings() {
        let program = r#"(do
  (let ++ (lambda x (+ x 1)))
  (let -- (lambda x (- x 1)))
  (let += (lambda a b (+ a b)))
  (let -= (lambda a b (- a b)))
  (let +=. (lambda a b (+. a b)))
  (let *=. (lambda a b (*. a b)))
  (let ++. (lambda x (+. x 1.0)))
  (let pull! (lambda xs (length xs)))
  (and
    (= (++ 1) 2)
    (= (-- 5) 4)
    (= (+= 2 3) 5)
    (= (-= 7 4) 3)
    (= (Dec->Int (+=. 2.5 0.5)) 3)
    (= (Dec->Int (*=. 1.5 2.0)) 3)
    (= (Dec->Int (++. 3.0)) 4)
    (= (pull! [1 2 3]) 3)))"#;
        let output = run_program_output(program);
        assert_eq!(output.trim(), "true");
    }

    #[test]
    fn test_infer_local_nested_set_target_does_not_require_bang() {
        let exprs = crate::parser::parse(
            "(do
                    (let at (lambda i xs (get i xs)))
                    (let partition (lambda xs n (do
                        (let a (vector (vector 0)))
                        (set! 0 1 (at 0 a))
                        a)))
                    partition)",
        )
        .expect("input should parse");
        let expr = exprs.first().expect("input should contain one expression");
        let inferred = crate::infer::infer_with_builtins_typed(
            expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            inferred.is_ok(),
            "local nested set! target should not require ! suffix, got: {:?}",
            inferred
        );
    }

    #[test]
    fn test_typed_optimization_beta_reduces_apply_alias_lambda_call() {
        let typed = infer_typed("(do ((lambda x (+ x 1)) 41))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(optimized.expr.to_lisp(), "42");
    }

    #[test]
    fn test_typed_optimization_apply_alias_beta_reduce_skips_managed_args() {
        let typed = infer_typed("(do ((lambda x (+ (get 0 x) (get 1 x))) (vector 10 20)))");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert_eq!(
            optimized.expr.to_lisp(),
            "((lambda x (+ (get 0 x) (get 1 x))) (vector 10 20))"
        );
    }

    #[test]
    fn test_typed_optimization_inline_does_not_drop_impure_unused_arg() {
        let typed = infer_typed("(do (let f (lambda x 1)) (f (print! (vector))) 0)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(print! (vector))"),
            "inlining should preserve eager evaluation of impure args, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_dce_keeps_unused_impure_top_level_definition() {
        let typed = infer_typed("(do (let side (print! (vector))) 1)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(let side (print! (vector)))"),
            "unused impure top-level definitions must not be removed, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_dce_keeps_dependencies_of_kept_impure_definition() {
        let typed =
            infer_typed("(do (let helper (lambda x x)) (let side (print! (helper (vector)))) 1)");
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();
        assert!(
            optimized_lisp.contains("(let helper (lambda x x))"),
            "DCE must keep deps of retained impure defs, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(let side (print! (helper (vector))))"),
            "retained impure def should still be present, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_map_short_name_fuses_to_direct_loop() {
        let typed = infer_typed(
            "(do (let vector-map (lambda xs fn (fn (get 0 xs)))) (let map (lambda fn xs (vector-map xs fn))) (map (lambda x (+ x 1)) (vector 41)))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(map "),
            "short map call should be inlined, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "map chain should lower to one loop, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_filter_short_name_fuses_to_direct_loop() {
        let typed = infer_typed(
            "(do (let vector-filter (lambda xs fn (fn (get 0 xs)))) (let filter (lambda fn xs (vector-filter xs fn))) (filter (lambda x (> x 0)) (vector 41)))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(filter "),
            "short filter call should be inlined, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(> (get __fuse_i __fuse_xs) 0)"),
            "filter predicate should be preserved in optimized expression, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_reduce_short_name_fuses_to_direct_loop() {
        let typed = infer_typed(
            "(do (let vector-reduce (lambda xs fn init (fn init (get 0 xs)))) (let reduce (lambda fn init xs (vector-reduce xs fn init))) (reduce (lambda a x (+ a x)) 10 (vector 32)))"
        );
        let optimized = crate::op::optimize_typed_ast(&typed);
        let optimized_lisp = optimized.expr.to_lisp();

        assert!(
            !optimized_lisp.contains("(reduce (lambda a x (+ a x)) 10 (vector 32))"),
            "reduce call should be lowered into direct loop, got: {}",
            optimized_lisp
        );
        assert!(
            optimized_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "reduce should lower to one loop, got: {}",
            optimized_lisp
        );
    }

    #[test]
    fn test_typed_optimization_map_map_map_chain_fuses_to_single_reduce_loop() {
        let expr = crate::parser::parse(
            "(map (lambda x (+ x 1))
                (map (lambda x (+ x 2))
                    (map (lambda x (+ x 3)) (vector 1 2 3))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused = crate::op::fuse_map_filter_reduce_for_test(&expr);
        let fused_lisp = fused.to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "map-only chain should fuse to a single loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(map (lambda"),
            "fused expression should not keep map calls in pipeline, got: {}",
            fused_lisp
        );
        assert_eq!(
            fused_lisp.matches("(while ").count(),
            1,
            "map-only chain should lower to exactly one loop, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_map_partial_application_fuses_by_hoisting_callable_once() {
        let expr = crate::parser::parse("(map (fp/add 1) (range 0 10))")
            .expect("input should parse")
            .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(let __fuse_callable_0"),
            "inline partial callable should be hoisted once before fused loop, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "map partial application should still fuse to a direct loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(map (fp/add 1)"),
            "fused expression should not keep original map call, got: {}",
            fused_lisp
        );

        assert_std_program_output_matches_with_and_without_optimizer(
            "(|> (range 0 10) (map (fp/add 1)))",
        );
    }

    #[test]
    fn test_typed_optimization_map_filter_filter_map_map_reduce_chain_fuses_to_single_reduce_loop()
    {
        let expr = crate::parser::parse(
            "(reduce
                (lambda a x (+ a x))
                0
                (map (lambda x (+ x 1))
                    (map (lambda x (+ x 2))
                        (filter (lambda x (> x 1))
                                (filter (lambda x (> x 0))
                                        (map (lambda x (+ x 3)) (vector 1 2 3)))))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused = crate::op::fuse_map_filter_reduce_for_test(&expr);
        let fused_lisp = fused.to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "map/filter/reduce chain should fuse into one loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(map (lambda"),
            "fused expression should not keep map calls in pipeline, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(filter (lambda"),
            "fused expression should not keep filter calls in pipeline, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(reduce "),
            "fused expression should not keep short reduce call, got: {}",
            fused_lisp
        );
        assert_eq!(
            fused_lisp.matches("(while ").count(),
            1,
            "map/filter/reduce chain should lower to exactly one loop, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_select_exclude_sum_range_fuses_with_whitelist_names() {
        let expr = crate::parser::parse(
            "(sum (map (lambda x (+ x 1))
                  (select (lambda x (> x 2))
                    (exclude (lambda x (= x 5))
                      (range 1 10)))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused = crate::op::fuse_map_filter_reduce_for_test(&expr);
        let fused_lisp = fused.to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "range source should fuse into a direct numeric loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(sum "),
            "sum should be absorbed into loop sink, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(select "),
            "select stage should be absorbed into loop guard, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(exclude "),
            "exclude stage should be absorbed into loop guard, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_range_exclusive_fuses_without_materializing_range() {
        let expr = crate::parser::parse("(sum (map (lambda x (* x x)) (range/exclusive 1 10)))")
            .expect("input should parse")
            .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "range/exclusive should fuse into a direct numeric loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(range/exclusive "),
            "fused range/exclusive pipeline must not materialize a range, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(map (lambda"),
            "fused range/exclusive pipeline must not keep map, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(sum "),
            "fused range/exclusive pipeline must not keep sum, got: {}",
            fused_lisp
        );

        for source in [
            "(sum (map (lambda x (* x x)) (range/exclusive 1 10)))",
            "(sum (range/exclusive 5 5))",
            "(sum (range/exclusive 6 5))",
            "(some? (lambda x (= x 4)) (range/exclusive 1 5))",
        ] {
            assert_std_program_output_matches_with_and_without_optimizer(source);
        }
    }

    #[test]
    fn test_typed_optimization_mean_aliases_fuse_to_single_pass_mean_loop() {
        let int_expr = crate::parser::parse(
            "(mean (map (lambda x (+ x 1)) (filter (lambda x (> x 2)) (range 1 10))))",
        )
        .expect("mean input should parse")
        .remove(0);
        let float_expr = crate::parser
            ::parse(
                "(mean/dec (map (lambda x (+. x 1.0)) (filter (lambda x (>. x 2.0)) (range/dec 1 10))))"
            )
            .expect("mean/dec input should parse")
            .remove(0);
        let avg_expr = crate::parser::parse("(avg 2 4)")
            .expect("avg input should parse")
            .remove(0);

        let int_fused = crate::op::fuse_map_filter_reduce_for_test(&int_expr).to_lisp();
        let float_fused = crate::op::fuse_map_filter_reduce_for_test(&float_expr).to_lisp();
        let avg_fused = crate::op::fuse_map_filter_reduce_for_test(&avg_expr).to_lisp();

        assert!(
            int_fused.contains("(while (< __fuse_i __fuse_i_end)"),
            "mean should fuse to one direct loop, got: {}",
            int_fused
        );
        assert!(
            !int_fused.contains("(mean "),
            "mean call should be fused away, got: {}",
            int_fused
        );
        assert!(
            float_fused.contains("(/. (get 0 __fuse_sum) (Int->Dec (get 0 __fuse_count)))"),
            "mean/dec should emit dec division by Int->Dec(count), got: {}",
            float_fused
        );
        assert!(
            !float_fused.contains("(mean/dec "),
            "mean/dec call should be fused away, got: {}",
            float_fused
        );
        assert_eq!(
            avg_fused, "(avg 2 4)",
            "avg should remain binary and unfused"
        );
    }

    #[test]
    fn test_typed_optimization_window_source_fuses_with_pipeline_sinks() {
        let expr = crate::parser::parse(
            "(reduce + 0 (map length (window 2 (vector (vector 1) (vector 2) (vector 3)))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "window source should fuse to bounded loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(window "),
            "window call should be lowered to source bindings, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.contains("(slice __fuse_i (+ __fuse_i __fuse_window_size) __fuse_xs)"),
            "window fusion should derive values via slice(i, i+size, xs), got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_zip_map_filter_unzip_is_not_fused() {
        let expr = crate::parser::parse(
            "(unzip (filter (lambda t (> (fst t) 2))
                    (map (lambda t (tuple (+ (fst t) 1) (snd t)))
                        (zip (tuple (vector 1 2 3 4) (vector true false true false))))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(zip "),
            "zip fusion should be disabled, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.contains("(unzip "),
            "unzip fusion should be disabled, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_zip_pair_form_is_not_fused() {
        let expr = crate::parser::parse(
            "(unzip (map (lambda t t)
                    (zip (pair (vector 1 2 3) (vector true false true)))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(zip "),
            "zip(pair ..) fusion should be disabled, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.contains("(unzip "),
            "unzip fusion should be disabled, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_zip_map_identity_collect_is_not_fused() {
        let expr = crate::parser::parse(
            "(map (lambda t t) (zip (tuple (vector 1 2 3) (vector true false true))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(zip "),
            "zip->map identity still needs row tuple values, so it should not fuse, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_wat_zip_map_destructuring_lambda_avoids_row_tuple_allocation() {
        let program = "(|> (zip { [1 2 3] [10 20 30] }) (map (lambda { a b } (+ a b))))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $v_zip"),
            "zip should be fused away, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $v_map"),
            "map should be fused away, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $tuple_new"),
            "destructuring zip map should avoid row tuple allocation, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("i32.load") && main_wat.contains("i32.add"),
            "fused loop should read both vectors via direct loads and add values, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_pipeline_inside_top_level_lambda_body_fuses() {
        let program = "(do (let fn (lambda (a b) (|> (range 1 (* a b)) sum))) (fn 25 2))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let wat = crate::wat::compile_program_to_wat_with_opts(&wrapped, true)
            .expect("wat compilation should succeed");
        let fn_start = wat
            .find("(func $v_fn")
            .expect("hoisted fn helper should exist");
        let fn_rest = &wat[fn_start..];
        let fn_end = fn_rest
            .find("\n  (func ")
            .and_then(|idx| if idx == 0 { None } else { Some(idx) })
            .unwrap_or(fn_rest.len());
        let fn_wat = &fn_rest[..fn_end];

        assert!(
            !fn_wat.contains("call $v_sum"),
            "pipeline inside top-level lambda body should fuse sum, got:\n{}",
            fn_wat
        );
        assert!(
            !fn_wat.contains("call $v_range"),
            "pipeline inside top-level lambda body should fuse range, got:\n{}",
            fn_wat
        );
        assert!(
            !fn_wat.contains("call $apply1_i32") && !fn_wat.contains("call $apply2_i32"),
            "pipeline inside top-level lambda body should not lower to higher-order apply chain, got:\n{}",
            fn_wat
        );
        assert!(
            fn_wat.contains("loop"),
            "pipeline inside top-level lambda body should become a direct loop, got:\n{}",
            fn_wat
        );
    }

    #[test]
    fn test_typed_optimization_some_and_every_fuse_to_short_circuit_loops() {
        let some_expr = crate::parser::parse(
            "(some? (lambda x (> x 20))
               (map (lambda x (+ x 1)) (range 1 10)))",
        )
        .expect("some input should parse")
        .remove(0);
        let every_expr = crate::parser::parse(
            "(every? (lambda x (> x 0))
                (filter (lambda x (> x 1)) (range 1 10)))",
        )
        .expect("every input should parse")
        .remove(0);

        let some_fused = crate::op::fuse_map_filter_reduce_for_test(&some_expr).to_lisp();
        let every_fused = crate::op::fuse_map_filter_reduce_for_test(&every_expr).to_lisp();

        assert!(
            some_fused.contains("(while"),
            "some? should lower to short-circuit while, got: {}",
            some_fused
        );
        assert!(
            every_fused.contains("(while"),
            "every? should lower to short-circuit while, got: {}",
            every_fused
        );
        assert!(
            !some_fused.contains("(some? "),
            "some? call should be fused, got: {}",
            some_fused
        );
        assert!(
            !every_fused.contains("(every? "),
            "every? call should be fused, got: {}",
            every_fused
        );
    }

    #[test]
    fn test_typed_optimization_indexed_variants_fuse_with_whitelist() {
        let expr = crate::parser::parse(
            "(reduce/i (lambda a x i (+ a (+ x i))) 0
                (map/i (lambda x i (+ x i))
                    (filter/i (lambda x i (> (+ x i) 3))
                        (range/int 1 8))))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "indexed variants over range/int should fuse to direct loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(reduce/i "),
            "reduce/i should be fused, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(map/i "),
            "map/i should be fused, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(filter/i "),
            "filter/i should be fused, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_some_i_every_i_and_range_float_fuse() {
        let some_i = crate::parser::parse("(some/i? (lambda x i (> (+ x i) 10)) (range/dec 1 6))")
            .expect("input should parse")
            .remove(0);
        let every_i = crate::parser::parse("(every/i? (lambda x i (> (+ x i) 0)) (range/int 1 6))")
            .expect("input should parse")
            .remove(0);
        let fused_some = crate::op::fuse_map_filter_reduce_for_test(&some_i).to_lisp();
        let fused_every = crate::op::fuse_map_filter_reduce_for_test(&every_i).to_lisp();

        assert!(
            fused_some.contains("(while"),
            "some/i? should short-circuit fuse, got: {}",
            fused_some
        );
        assert!(
            fused_every.contains("(while"),
            "every/i? should short-circuit fuse, got: {}",
            fused_every
        );
        assert!(
            !fused_some.contains("(some/i? "),
            "some/i? should be fused, got: {}",
            fused_some
        );
        assert!(
            !fused_every.contains("(every/i? "),
            "every/i? should be fused, got: {}",
            fused_every
        );
        assert!(
            fused_some.contains("(Int->Dec"),
            "range/dec fusion should convert loop index to dec value, got: {}",
            fused_some
        );
    }

    #[test]
    fn test_typed_optimization_slice_source_fuses_with_map_filter_reduce() {
        let expr = crate::parser
            ::parse(
                "(reduce + 0 (map (lambda x (* x x)) (filter even? (slice 1 6 (vector 1 2 3 4 5 6 7)))))"
            )
            .expect("input should parse")
            .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
            "slice source should fuse to start/end bounded loop, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(slice "),
            "slice call should be eliminated by fusion source lowering, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(reduce "),
            "reduce should be fused, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_find_fuses_over_filtered_stream() {
        let expr = crate::parser
            ::parse(
                "(find (lambda x (= x 16)) (map (lambda x (* x x)) (filter even? (vector 1 2 3 4 5 6))))"
            )
            .expect("input should parse")
            .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while"),
            "find should fuse to short-circuit while, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(find "),
            "find call should be fused, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.contains("(set! 0") && fused_lisp.contains("__fuse_out)"),
            "find fusion should update output index inside fused loop, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_count_fuses_without_filter_result() {
        let expr = crate::parser::parse(
            "(count (lambda x (= (% x 2) 0))
               (map (lambda x (+ x 1)) (range 0 100)))",
        )
        .expect("input should parse")
        .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            fused_lisp.contains("(while"),
            "count should fuse to a direct loop, got: {fused_lisp}"
        );
        assert!(
            !fused_lisp.contains("(count ")
                && !fused_lisp.contains("(filter ")
                && !fused_lisp.contains("(map "),
            "count/map pipeline should not retain allocating stages, got: {fused_lisp}"
        );

        let src = "(count (lambda x (= (% x 2) 0)) (map (lambda x (+ x 1)) (range 0 100)))";
        let plain = run_program_output_with_std_and_opts(src, false);
        let optimized = run_program_output_with_std_and_opts(src, true);
        assert_eq!(optimized, plain);
        assert_eq!(optimized, "50");
    }

    #[test]
    fn test_typed_optimization_take_drop_aliases_fuse_as_slice_sources() {
        let programs = [
            "(reduce + 0 (map (lambda x x) (take/first 3 (vector 1 2 3 4 5))))",
            "(reduce + 0 (map (lambda x x) (drop/first 2 (vector 1 2 3 4 5))))",
            "(reduce + 0 (map (lambda x x) (take/last 2 (vector 1 2 3 4 5))))",
            "(reduce + 0 (map (lambda x x) (drop/last 2 (vector 1 2 3 4 5))))",
        ];

        for program in programs {
            let expr = crate::parser::parse(program)
                .expect("input should parse")
                .remove(0);
            let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();
            assert!(
                fused_lisp.contains("(while (< __fuse_i __fuse_i_end)"),
                "take/drop alias source should fuse via slice-style bounded loop, got: {}",
                fused_lisp
            );
            assert!(
                !fused_lisp.contains("(reduce "),
                "reduce should be fused, got: {}",
                fused_lisp
            );
        }
    }

    #[test]
    fn test_typed_optimization_flat_stage_fuses_as_one_level_nested_loops() {
        let expr = crate::parser::parse("(flat (map (lambda x (vector x x)) (vector 1 2 3)))")
            .expect("input should parse")
            .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            !fused_lisp.contains("(flat "),
            "flat should be fused away, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.matches("(while ").count() >= 2,
            "flat fusion should emit nested loops (outer + one-level inner), got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_typed_optimization_flat_map_reduce_fuses_as_one_level_nested_loops() {
        let expr =
            crate::parser::parse("(reduce + 0 (flat-map (lambda x (vector x x)) (vector 1 2 3)))")
                .expect("input should parse")
                .remove(0);
        let fused_lisp = crate::op::fuse_map_filter_reduce_for_test(&expr).to_lisp();

        assert!(
            !fused_lisp.contains("(flat-map "),
            "flat-map should be fused away, got: {}",
            fused_lisp
        );
        assert!(
            !fused_lisp.contains("(reduce "),
            "reduce should be fused, got: {}",
            fused_lisp
        );
        assert!(
            fused_lisp.matches("(while ").count() >= 2,
            "flat-map reduce fusion should emit nested loops, got: {}",
            fused_lisp
        );
    }

    #[test]
    fn test_wat_pipeline_map_filter_reduce_fuses_to_single_reduce_loop_in_codegen_path() {
        let program = "(|> [ 1 2 3 4 5 ] (filter even?) (map square) (reduce + 0))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $v_filter"),
            "main should not call v_filter after fusion, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $v_map"),
            "main should not call v_map after fusion, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $v_reduce"),
            "main should not call v_reduce after direct loop fusion, got:\n{}",
            main_wat
        );
        assert_eq!(
            main_wat
                .lines()
                .filter(|line| line.trim() == "loop")
                .count(),
            1,
            "main should contain a single lowered loop after fusion, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_fused_map_does_not_allocate_synthetic_process_closure() {
        let program = "(let xs [1 2 3]) (map (lambda x (+ x 1)) xs)";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $closure_new"),
            "fused map should not allocate a process closure in main, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $apply1_i32"),
            "fused map should not dynamically apply its lambda in main, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_direct_local_capturing_lambda_call_does_not_allocate_closure() {
        let program =
            "(let run (lambda n (do (let y (length ARGV)) (let f (lambda x (+ x y))) (f n)))) (run 41)";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        let run_start = wat
            .find("(func $v_run")
            .or_else(|| wat.find("(func (export \"main\")"))
            .expect("run or main function should exist");
        let run_end = wat[run_start + 1..]
            .find("\n  (func ")
            .map(|offset| run_start + 1 + offset)
            .unwrap_or(wat.len());
        let run_wat = &wat[run_start..run_end];

        if std::env::var("QUE_DEVIRTUALIZE")
            .map(|v| v.eq_ignore_ascii_case("off") || v == "0" || v.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            assert!(
                run_wat.contains("call $closure_new"),
                "devirtualization off should keep safe closure allocation path, got:\n{}",
                run_wat
            );
        } else {
            assert!(
                !run_wat.contains("call $closure_new"),
                "direct local capturing lambda call should not allocate closure, got:\n{}",
                run_wat
            );
            assert!(
                !run_wat.contains("call $apply1_i32"),
                "direct local capturing lambda call should not dynamically apply, got:\n{}",
                run_wat
            );
        }
    }

    #[test]
    fn test_wat_direct_main_helper_group_lifts_sibling_captures() {
        let program = r#"
            (let xs [])
            (let add! (lambda x (push! x xs)))
            (letrec fill! (lambda n
              (if (= n 0)
                  0
                  (do (add! n) (fill! (- n 1))))))
            (fill! 3)
            (length xs)
        "#;
        let wat = compile_std_program_to_wat(program, true);

        if std::env::var("QUE_DEVIRTUALIZE")
            .map(|v| v.eq_ignore_ascii_case("off") || v == "0" || v.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            return;
        }

        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        let fill_wat = named_wat_function(&wat, "v_fill_bang_");
        for (label, generated) in [("main", main_wat), ("fill!", fill_wat)] {
            assert!(
                !generated.contains("call $closure_new"),
                "direct-only helper group should not allocate closures in {label}, got:\n{}",
                generated
            );
            assert!(
                !generated.contains("call $apply1_i32"),
                "direct-only helper group should not dynamically dispatch in {label}, got:\n{}",
                generated
            );
        }
    }

    #[test]
    fn test_wat_closure_runtime_uses_header_check_not_sign_bit_tagging() {
        let program = "(do (let mk (lambda x (lambda y (+ x y)))) (let f (mk 2)) (f 5))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat = crate::wat::compile_program_to_wat_with_opts(&wrapped, true)
            .expect("wat compilation should succeed");

        assert!(
            wat.contains("(func $is_closure_ptr"),
            "closure runtime should expose header-based closure classification, got:\n{}",
            wat
        );
        assert!(
            wat.contains("i32.const 1131176307"),
            "closure runtime should use the closure header magic, got:\n{}",
            wat
        );
        assert!(
            !wat.contains("i32.const -2147483648") && !wat.contains("i32.const 2147483647"),
            "closure runtime should not depend on sign-bit tagging anymore, got:\n{}",
            wat
        );
    }

    include!("../tests/fixtures/ownership.rs");

    #[test]
    fn ownership_regressions_preserve_expected_values() {
        for &(name, source, expected) in OWNERSHIP_CASES {
            for opt in [false, true] {
                let actual = run_program_output_with_std_and_opts(source, opt);
                assert_eq!(actual, expected, "{name} (opt={opt})");
            }
        }
    }

    include!("../tests/fixtures/first_class_functions.rs");

    #[test]
    fn first_class_functions_preserve_call_and_capture_semantics() {
        for &(name, source, expected) in FIRST_CLASS_FUNCTIONS {
            for opt in [false, true] {
                let actual = run_program_output_with_std_and_opts(source, opt);
                assert_eq!(actual, expected, "{name} (opt={opt})");
            }
        }
    }

    #[test]
    fn test_wat_dynamic_apply_preserves_nested_unary_closure_semantics() {
        // `Int -> Int -> Int` does not encode whether the source was a
        // two-argument lambda or a unary lambda returning another unary
        // lambda. The runtime apply fast path must inspect the actual closure
        // and fall back to successive unary applications for this shape.
        let program = r#"(do
            (record Item x Int)
            (let outer
              (lambda n
                (do
                  (let r (Item n))
                  (lambda plus
                    (lambda unused (+ plus (Item/x r)))))))
            (((outer 7) 3) 0))"#;

        assert_std_program_output_matches_with_and_without_optimizer(program);
        assert_eq!(run_program_output_with_std_and_opts(program, true), "10");
    }

    #[test]
    fn test_wat_dynamic_apply_preserves_curried_immediate_function_argument() {
        // Passing the curried function through another lambda makes lowering
        // use the dynamic two-argument helper. The function value is still a
        // unary immediate function tag, so apply2 must perform two successive
        // unary applications rather than trap.
        let program = r#"(do
            ((lambda f ((f 7) 3))
             (lambda x (lambda y x))))"#;

        assert_std_program_output_matches_with_and_without_optimizer(program);
        assert_eq!(run_program_output_with_std_and_opts(program, true), "7");
    }

    #[test]
    fn test_wat_pipeline_with_wrapper_barrier_still_segment_fuses() {
        let program =
            "(do (let mymap (lambda fn xs (map square xs))) (|> (range 1 10) (filter even?) (mymap square) (map square) (reduce + 0)))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let fused_wrapped = match &wrapped {
            crate::parser::Expression::Apply(items)
                if matches!(items.first(), Some(crate::parser::Expression::Word(w)) if w == "do")
                    && items.len() > 1 =>
            {
                let mut out = items.clone();
                let last = out.len() - 1;
                out[last] = crate::op::fuse_map_filter_reduce_for_test(&out[last]);
                crate::parser::Expression::Apply(out)
            }
            _ => crate::op::fuse_map_filter_reduce_for_test(&wrapped),
        };
        let reinfer = crate::infer::infer_with_builtins_typed(
            &fused_wrapped,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            reinfer.is_ok(),
            "segmented fused wrapper case must re-infer; got: {}",
            reinfer.err().unwrap_or_else(|| "unknown error".to_string())
        );

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $v_filter"),
            "main should not call v_filter when left segment fuses, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $v_reduce"),
            "main should not call v_reduce when right segment fuses, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("\n    block\n      loop\n"),
            "main should contain lowered loop(s) after segmentation fusion, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_post_opt_dce_drops_unused_top_level_user_def() {
        let program =
            "(do (let unused_dce_probe (lambda x (+ x 1))) (let used_dce_probe (lambda x (+ x 2))) (used_dce_probe 3))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };

        let wat =
            crate::wat::compile_program_to_wat(&wrapped).expect("wat compilation should succeed");
        assert!(
            !wat.contains("$v_unused_dce_probe"),
            "post-optimization DCE should remove unused top-level def from emitted wat, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_fused_user_entry_reinfers_in_optimizer_seed_path() {
        let program = "(|> [ 1 2 3 4 5 ] (filter even?) (map square) (reduce + 0))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let fused_wrapped = match &wrapped {
            crate::parser::Expression::Apply(items)
                if matches!(items.first(), Some(crate::parser::Expression::Word(w)) if w == "do")
                    && items.len() > 1 =>
            {
                let mut out = items.clone();
                let last = out.len() - 1;
                out[last] = crate::op::fuse_map_filter_reduce_for_test(&out[last]);
                crate::parser::Expression::Apply(out)
            }
            _ => crate::op::fuse_map_filter_reduce_for_test(&wrapped),
        };
        let reinfer = crate::infer::infer_with_builtins_typed(
            &fused_wrapped,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(
            reinfer.is_ok(),
            "fused whole-program expression must re-infer; got: {}",
            reinfer.err().unwrap_or_else(|| "unknown error".to_string())
        );
    }

    fn has_non_word_call_head(expr: &crate::parser::Expression) -> bool {
        match expr {
            crate::parser::Expression::Apply(items) => {
                if items.is_empty() {
                    return false;
                }
                if !matches!(items.first(), Some(crate::parser::Expression::Word(_))) {
                    return true;
                }
                items.iter().any(has_non_word_call_head)
            }
            _ => false,
        }
    }

    #[test]
    fn test_fused_pipeline_expression_has_word_only_call_heads() {
        let expr =
            crate::parser::parse("(reduce + 0 (map square (filter even? (vector 1 2 3 4 5))))")
                .expect("input should parse")
                .remove(0);
        let fused = crate::op::fuse_map_filter_reduce_for_test(&expr);
        assert!(
            !has_non_word_call_head(&fused),
            "fused expression must not contain non-word call heads: {}",
            fused.to_lisp()
        );
    }

    #[test]
    fn test_optimized_wrapped_pipeline_has_word_only_call_heads() {
        let program = "(|> [ 1 2 3 4 5 ] (filter even?) (map square) (reduce + 0))";
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let (_typ, typed) = crate::infer::infer_with_builtins_typed(
            &wrapped,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("wrapped should infer");
        let optimized = crate::op::optimize_typed_ast(&typed);
        assert!(
            !has_non_word_call_head(&optimized.expr),
            "optimized wrapped expression must not contain non-word call heads: {}",
            optimized.expr.to_lisp()
        );
    }

    #[test]
    fn test_wasm_lsp_hover_map_is_specialized_in_call_context() {
        let hover_json = crate::wasm_api::lsp_hover(r#"(map reverse ["G"])"#.to_string(), 0, 1);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(
            contents,
            "map : ([Char] -> [Char]) -> [[Char]] -> [[Char]] | effects: unknown-call"
        );
    }

    #[test]
    fn test_wasm_lsp_hover_enum_equality_operator_has_a_signature() {
        let program = "(enum Letter A B C)\n(=~ B C)";
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 1, 1);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");
        let contents = hover
            .get("contents")
            .and_then(|value| value.as_str())
            .expect("enum equality operator should have hover contents");

        assert_eq!(contents, "=~ : Enum -> Enum -> Bool");
    }

    #[test]
    fn test_wasm_lsp_hover_reports_enum_variant_type_in_declaration_and_match_arm() {
        let program = "(enum Direction Forward Down Up)\n(match Forward Forward 1 Down 2 Up 3)";
        for (line, character) in [(0, 16), (1, 15)] {
            let hover_json = crate::wasm_api::lsp_hover(program.to_string(), line, character);
            let hover: serde_json::Value =
                serde_json::from_str(&hover_json).expect("hover response should be valid JSON");
            let contents = hover["contents"]
                .as_str()
                .expect("enum variant should have hover contents");
            assert_eq!(contents, "Forward : Direction");
        }
    }

    #[test]
    fn test_wasm_lsp_hover_reports_payload_constructor_and_pattern_field_types() {
        let program = "(enum Tree Empty (Node value Int left Tree right Tree))\n(let tree (Node 4 Empty Empty))\n(match tree Empty 0 (Node value left right) value)";
        for (line, character, expected) in [
            (1, 6, "tree : Tree"),
            (1, 12, "Node : Int -> Tree -> Tree -> Tree"),
            (2, 27, "value : Int"),
        ] {
            let hover_json = crate::wasm_api::lsp_hover(program.to_string(), line, character);
            let hover: serde_json::Value =
                serde_json::from_str(&hover_json).expect("valid hover JSON");
            let contents = hover["contents"]
                .as_str()
                .expect("payload enum hover contents");
            assert!(contents.contains(expected), "unexpected hover: {contents}");
        }
    }

    #[test]
    fn test_wasm_lsp_hover_specializes_generic_constructor_per_occurrence() {
        // The trailing `Just` pattern is syntax rather than an evaluated
        // occurrence, so it must not shift the two constructor calls above.
        let source = r#"(enum Maybe T Nope (Just value T))
(let a (Just 3))
(let b (Just "x"))
{(match a Nope 0 (Just n) n)
 (match b Nope "" (Just n) n)}"#;
        for (line, expected) in [
            (1, "Just : Int -> (Maybe Int)"),
            (2, "Just : [Char] -> (Maybe [Char])"),
        ] {
            let hover: serde_json::Value =
                serde_json::from_str(&crate::wasm_api::lsp_hover(source.to_string(), line, 10))
                    .expect("hover should be valid JSON");
            let contents = hover["contents"]
                .as_str()
                .expect("generic constructor should have hover contents");
            assert_eq!(contents, expected, "wrong hover on line {line}");
        }
    }

    #[test]
    fn test_wasm_lsp_completions_include_payload_enum_constructor() {
        let program = "(enum Tree Empty (Node value Int left Tree right Tree))\nNo";
        let completion_json = crate::wasm_api::lsp_completions_at(program.to_string(), 1, 2);
        let items: serde_json::Value = serde_json::from_str(&completion_json)
            .expect("completion response should be valid JSON");
        let item = items
            .as_array()
            .expect("completion response should be an array")
            .iter()
            .find(|item| item["label"] == "Node")
            .expect("payload constructor should be offered as a completion");
        assert_eq!(item["detail"], "Int -> Tree -> Tree -> Tree");
        assert_eq!(item["kind"], "function");
    }

    #[test]
    fn test_wasm_lsp_hover_distinguishes_repeated_pipeline_stages() {
        let source = "(|> (range 1 10) (map square) (map Integer->String))";
        let first: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(source.to_string(), 0, 19))
                .expect("first hover should be valid JSON");
        let second: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(source.to_string(), 0, 32))
                .expect("second hover should be valid JSON");
        let first_text = first["contents"]
            .as_str()
            .expect("first hover should exist");
        let second_text = second["contents"]
            .as_str()
            .expect("second hover should exist");

        assert!(
            first_text.contains("(Int -> Int) -> [Int] -> [Int]"),
            "first map should use square's type, got: {first_text}"
        );
        assert!(
            second_text.contains("(Int -> [Char]) -> [Int] -> [[Char]]"),
            "second map should use Integer->String's type, got: {second_text}"
        );
    }

    #[test]
    fn test_wasm_lsp_completions_at_matches_namespaced_prefix_with_slash() {
        let completion_json = crate::wasm_api::lsp_completions_at(
            "(let data/manager_id 1)\n(let data/department_id 2)\ndata/".to_string(),
            2,
            5,
        );
        let items: serde_json::Value = serde_json::from_str(&completion_json)
            .expect("completion response should be valid JSON");
        let labels: Vec<String> = items
            .as_array()
            .expect("completion response should be an array")
            .iter()
            .filter_map(|item| {
                item.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();

        assert!(
            labels.iter().any(|label| label == "data/department_id"),
            "expected namespaced symbol after data/, got: {:?}",
            labels
        );
    }

    #[test]
    fn test_wasm_lsp_completions_include_typed_literals() {
        for (prefix, expected_label, expected_detail) in [
            ("tr", "true", "Bool"),
            ("fa", "false", "Bool"),
            ("ni", "nil", "()"),
        ] {
            let completion_json =
                crate::wasm_api::lsp_completions_at(prefix.to_string(), 0, prefix.len() as u32);
            let items: serde_json::Value = serde_json::from_str(&completion_json)
                .expect("completion response should be valid JSON");
            let item = items
                .as_array()
                .expect("completion response should be an array")
                .iter()
                .find(|item| item["label"] == expected_label)
                .expect("literal should be offered as a completion");

            assert_eq!(item["kind"], "constant");
            assert_eq!(item["detail"], expected_detail);
        }
    }

    #[test]
    fn test_wasm_lsp_completions_include_contract_keywords() {
        for (prefix, expected_label) in [("req", "requires"), ("ens", "ensures")] {
            let completion_json =
                crate::wasm_api::lsp_completions_at(prefix.to_string(), 0, prefix.len() as u32);
            let items: serde_json::Value = serde_json::from_str(&completion_json)
                .expect("completion response should be valid JSON");
            let item = items
                .as_array()
                .expect("completion response should be an array")
                .iter()
                .find(|item| item["label"] == expected_label)
                .expect("contract keyword should be offered as a completion");
            assert_eq!(item["kind"], "keyword");
        }
    }

    #[test]
    fn test_lsp_base_environment_includes_stdin_host_externs() {
        let std_defs = crate::lsp_native_core::load_std_definitions();
        let (_env, _next_id, signatures, effects) =
            crate::lsp_native_core::build_base_environment(&std_defs);

        assert_eq!(
            signatures.get("stdin!").map(String::as_str),
            Some("() -> [Char]")
        );
        assert_eq!(
            signatures.get("stdin/chunks!").map(String::as_str),
            Some("Int -> ([Char] -> Bool) -> Bool")
        );
        assert_eq!(
            signatures.get("time!").map(String::as_str),
            Some("() -> Int")
        );
        assert_eq!(
            signatures.get("random!").map(String::as_str),
            Some("() -> Int")
        );
        assert_eq!(
            effects.get("stdin!").copied(),
            Some(crate::infer::EffectFlags::IO)
        );
        assert_eq!(
            effects.get("stdin/chunks!").copied(),
            Some(crate::infer::EffectFlags::IO)
        );
        assert_eq!(
            effects.get("time!").copied(),
            Some(crate::infer::EffectFlags::IO)
        );
        assert_eq!(
            effects.get("random!").copied(),
            Some(crate::infer::EffectFlags::IO)
        );
    }

    #[test]
    fn test_wasm_lsp_completions_include_stdin_host_externs() {
        let completion_json = crate::wasm_api::lsp_completions_at("stdin".to_string(), 0, 5);
        let items: serde_json::Value = serde_json::from_str(&completion_json)
            .expect("completion response should be valid JSON");
        let labels: Vec<String> = items
            .as_array()
            .expect("completion response should be an array")
            .iter()
            .filter_map(|item| {
                item.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();

        assert!(labels.iter().any(|label| label == "stdin!"));
        assert!(labels.iter().any(|label| label == "stdin/chunks!"));
        let completion_json = crate::wasm_api::lsp_completions_at("time".to_string(), 0, 4);
        let items: serde_json::Value = serde_json::from_str(&completion_json)
            .expect("completion response should be valid JSON");
        let labels: Vec<String> = items
            .as_array()
            .expect("completion response should be an array")
            .iter()
            .filter_map(|item| {
                item.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        assert!(labels.iter().any(|label| label == "time!"));
    }

    #[test]
    fn test_wasm_lsp_completions_include_core_builtin_pop_helpers() {
        let completion_json = crate::wasm_api::lsp_completions_at("pop".to_string(), 0, 3);
        let items: serde_json::Value = serde_json::from_str(&completion_json)
            .expect("completion response should be valid JSON");
        let labels: Vec<String> = items
            .as_array()
            .expect("completion response should be an array")
            .iter()
            .filter_map(|item| {
                item.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();

        assert!(
            labels.iter().any(|label| label == "pop!"),
            "expected pop! completion, got: {:?}",
            labels
        );
        assert!(
            labels.iter().any(|label| label == "pop-val!"),
            "expected pop-val! completion, got: {:?}",
            labels
        );
    }

    #[test]
    fn test_wasm_lsp_hover_map_alone_is_generic() {
        let hover_json =
            crate::wasm_api::lsp_hover("(let xs (map reverse [\"G\"]))\nmap".to_string(), 1, 1);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(
            contents,
            "map : (T -> K) -> [T] -> [K] | effects: unknown-call"
        );
    }

    #[test]
    fn test_wasm_lsp_hover_map_in_incomplete_call_uses_std_signature() {
        let hover_json = crate::wasm_api::lsp_hover("(map )".to_string(), 0, 2);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(
            contents,
            "map : (T -> K) -> [T] -> [K] | effects: unknown-call"
        );
    }

    #[test]
    fn test_wasm_lsp_hover_string_to_integer_in_incomplete_call_uses_std_signature() {
        let hover_json = crate::wasm_api::lsp_hover("(String->Integer )".to_string(), 0, 8);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(contents, "String->Integer : [Char] -> Int");
    }

    #[test]
    fn test_wasm_lsp_hover_public_map_in_incomplete_call_uses_library_signature() {
        let hover_json = crate::wasm_api::lsp_hover("(map )".to_string(), 0, 2);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.starts_with("map : (T -> K) -> [T] -> [K]"),
            "expected public map fallback hover, got: {}",
            contents
        );
    }

    #[test]
    fn test_lsp_type_var_rendering_preserves_distinct_generic_positions() {
        assert_eq!(
            crate::lsp_native_core::normalize_signature("T12 -> T12 -> T13"),
            "T -> T -> K"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_signature("T7 -> T8 -> [T7]"),
            "T -> K -> [T]"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_signature("(T -> K) -> [T] -> [K]"),
            "(T -> K) -> [T] -> [K]"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_signature("Int -> T17 -> Int -> {Int T}"),
            "Int -> T -> Int -> {Int T}"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_signature("Int -> T17 -> Int -> {Int K}"),
            "Int -> T -> Int -> {Int K}"
        );
        assert_eq!(
            crate::lsp_native_core::strip_type_var_numbers(
                "Cannot unify T12 with T13 in T12 -> [T13]"
            ),
            "Cannot unify T with K in T -> [K]"
        );
    }

    #[test]
    fn test_lsp_diagnostic_normalization_preserves_plain_uppercase_function_name() {
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message(
                "Impure function 'J' must end with '!'"
            ),
            "Impure function 'J' must end with '!'"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message("Cannot unify T15 with T16"),
            "Cannot unify T with K"
        );
    }

    #[test]
    fn test_lsp_diagnostic_normalization_restores_generated_source_names() {
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message(
                "mut variable '__block_42_current' cannot be captured"
            ),
            "mut variable 'current' cannot be captured"
        );
        assert_eq!(
            crate::lsp_native_core::restore_generated_source_names(
                "while (and (> __block_0_j 0) (<= __block_0_j n))"
            ),
            "while (and (> j 0) (<= j n))"
        );
        assert_eq!(
            crate::lsp_native_core::restore_generated_source_names("__block_7___block_0_j"),
            "j"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message(
                "in value '_let_temp_vec_10000_42': index not proven safe"
            ),
            "in value 'destructured-vector': index not proven safe"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message(
                "cannot unify _let_temp_tuple_10000_7 with _arg_12"
            ),
            "cannot unify destructured-tuple with destructured-argument"
        );
        assert_eq!(
            crate::lsp_native_core::normalize_diagnostic_message("unknown value '_private_name'"),
            "unknown value '_private_name'"
        );
    }

    #[test]
    fn test_lsp_static_analysis_summary_hides_destructuring_temporary() {
        let message = "static bounds: index not proven safe: `(get 0 _let_temp_vec_10000_42)`";
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_summary(message),
            "index not proven safe: `(get 0 destructured-vector)`"
        );
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_snippet(message).as_deref(),
            Some("(get 0 destructured-vector)")
        );
    }

    #[test]
    fn test_lsp_static_analysis_snippet_restores_multi_index_get_sugar() {
        let message = "static bounds: index not proven safe: `(get y (get x m))`";
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_snippet(message).as_deref(),
            Some("(get x y m)")
        );
    }

    #[test]
    fn test_lsp_static_analysis_snippet_preserves_nonempty_operation() {
        let message = "static bounds: vector may be empty: `(pop-val! xs)`";
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_snippet(message).as_deref(),
            Some("(pop-val! xs)")
        );
    }

    #[test]
    fn test_lsp_static_analysis_snippet_preserves_arithmetic_operation() {
        let message = "static arithmetic: divisor may be zero: `(/ total divisor)`";
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_snippet(message).as_deref(),
            Some("(/ total divisor)")
        );
    }

    #[test]
    fn test_lsp_static_analysis_summary_is_short_and_has_no_category_prefix() {
        let message = "static arithmetic: divisor may be zero: `(/ x d)`\nhelp: guard it with `(not (= d 0))`";
        assert_eq!(
            crate::lsp_native_core::static_analysis_diagnostic_summary(message),
            "divisor may be zero: `(/ x d)`"
        );
    }

    #[test]
    fn test_lsp_static_analysis_range_is_scoped_to_originating_top_level_form() {
        let source = "(let xs [])\n(get 0 xs)\n(get 0 xs)";
        let message = "static bounds: index not proven safe: `(get 0 xs)`";
        let first = crate::lsp_native_core::static_analysis_diagnostic_ranges(source, message, 1);
        let second = crate::lsp_native_core::static_analysis_diagnostic_ranges(source, message, 2);
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].start.line, 1);
        assert_eq!(second[0].start.line, 2);
    }

    #[test]
    fn test_lsp_static_analysis_bare_pipeline_stage_points_to_stage() {
        let source = "(let result (|> parts pop-val!))";
        let message = "static bounds: vector may be empty: `(pop-val! parts)`";
        let ranges = crate::lsp_native_core::static_analysis_diagnostic_ranges(source, message, 0);
        assert_eq!(
            ranges.len(),
            1,
            "expected the bare pipeline stage: {ranges:?}"
        );
        let range = ranges[0];
        assert_eq!(range.start.line, 0);
        assert_eq!(range.start.character, 22);
        assert_eq!(range.end.character, 30);
        assert_eq!(
            &source[range.start.character as usize..range.end.character as usize],
            "pop-val!"
        );
    }

    #[test]
    fn test_lsp_type_error_range_is_scoped_to_originating_function() {
        let source = "(let f (lambda (x) (+ x true)))\n(let g (lambda (x) (+ x true)))";
        let scope = crate::infer::InferErrorScope {
            user_top_form: 1,
            lambda_path: vec![0],
        };
        let ranges = crate::lsp_native_core::infer_error_ranges(
            source,
            "Cannot unify Int with Bool",
            Some(&scope),
            Some("(+ x true)"),
        );
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].start.line, 1);
    }

    #[test]
    fn test_wasm_lsp_type_error_in_bare_pipeline_stage_points_to_stage() {
        let source = "(let xs (range 1 100))\n\n(|> xs avg)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let diagnostic = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .find(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("Argument 1 of avg"))
            })
            .unwrap_or_else(|| panic!("expected avg diagnostic, got: {diagnostics_json}"));

        assert_eq!(diagnostic["range"]["start"]["line"], serde_json::json!(2));
        assert_eq!(
            diagnostic["range"]["start"]["character"],
            serde_json::json!(7)
        );
        assert_eq!(diagnostic["range"]["end"]["line"], serde_json::json!(2));
        assert_eq!(
            diagnostic["range"]["end"]["character"],
            serde_json::json!(10)
        );
    }

    #[test]
    fn test_wasm_lsp_completion_keeps_library_functions_with_local_bindings() {
        let completions_json =
            crate::wasm_api::lsp_completions_at("(let xs [1 2 3])\nma".to_string(), 1, 2);
        let completions: serde_json::Value = serde_json::from_str(&completions_json)
            .expect("completions response should be valid JSON");
        assert!(
            completions
                .as_array()
                .expect("completions should be an array")
                .iter()
                .any(|item| item["label"] == serde_json::json!("map")),
            "{completions_json}"
        );
    }

    #[test]
    fn test_static_analysis_user_form_count_includes_destructuring_expansion() {
        let source = r#"(let inp "1,2")
(let [a b] (split "," inp))
{a b}
(let inp2 (split "," inp))
(get 0 inp2)
(get 1 inp2)"#;
        let raw_count = crate::lsp_native_core::parse_user_exprs_for_symbol_collection(source)
            .expect("source should parse")
            .len();
        let expanded_count = crate::lsp_native_core::desugared_user_form_count(source)
            .expect("source should desugar");

        assert_eq!(raw_count, 7);
        assert_eq!(expanded_count, 8);
    }

    #[test]
    fn test_lsp_static_analysis_directive_is_limited_to_leading_comment_header() {
        assert!(crate::lsp_native_core::lsp_static_analysis_enabled(
            "\n; title\n; use-strict-warnings!\n(let x 1)"
        ));
        assert!(!crate::lsp_native_core::lsp_static_analysis_enabled(
            "(let x 1)\n; use-strict-warnings!"
        ));
        assert_eq!(
            crate::lsp_native_core::static_analysis_directive("; use-strict-errors!\n(get 3 [1])"),
            crate::lsp_native_core::StaticAnalysisDirective::Errors
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_allow_impure_uppercase_function_without_suffix() {
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(
            r#"(let J
  (lambda (xs)
    (push! 1 xs)
    xs))"#
                .to_string(),
        );
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        assert_eq!(diagnostics, serde_json::json!([]));
    }

    #[test]
    fn test_wasm_lsp_hover_let_binding_uses_rhs_type_without_extra_usage() {
        let hover_json =
            crate::wasm_api::lsp_hover(r#"(let xs (map reverse ["G"]))"#.to_string(), 0, 5);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(contents, "xs : [[Char]]");
    }

    #[test]
    fn test_wasm_lsp_hover_keeps_locally_inferred_types_in_a_bad_form() {
        let program = r#"(let valid-position?
  (lambda (entry)
    (let {lo hi letter password} entry)
    (let a (= (get (- lo 1) password) letter))
    (let b (= (get (- hi 1) password) letter))
    (not (= a b))))"#;

        for (line, character, expected) in [(2, 10, "lo : Int"), (3, 9, "a : Bool")] {
            let hover: serde_json::Value = serde_json::from_str(&crate::wasm_api::lsp_hover(
                program.to_string(),
                line,
                character,
            ))
            .expect("hover response should be valid JSON");
            assert_eq!(hover["contents"], expected, "at {line}:{character}");
        }

        let diagnostics: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_diagnostics(program.to_string()))
                .expect("diagnostics should be valid JSON");
        assert!(
            diagnostics
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("expected Int but got Bool")))),
            "the type error must still be diagnosed: {diagnostics}"
        );
    }

    #[test]
    fn test_wasm_lsp_hover_reports_nested_current_after_unless() {
        let program = r#"; use-strict-warnings!
(let search? (lambda (target xs)
  (letrec bs? (lambda (left right)
    (if (or (< left 0) (> left right)) false
      (block
        (let index (+ left (/ (- right left) 2)))
        (unless (in-bounds? index xs) false
          (block
            (let current (get index xs))
            (cond (= target current) true
                  (= index infinity) false
                  (> target current) (bs? (+ index 1) right)
                  (bs? left (- index 1)))))))))
  (bs? 0 (- (length xs) 1))))

(search? 42 (range 1 100))"#;
        let hover: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 8, 18))
                .expect("hover response should be valid JSON");
        let diagnostics: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_diagnostics(program.to_string()))
                .expect("diagnostics should be valid JSON");
        assert_eq!(
            hover["contents"], "current : Int",
            "hover: {hover}; diagnostics: {diagnostics}"
        );
    }

    #[test]
    fn test_wasm_lsp_hover_enum_vector_let_binding_uses_rhs_type() {
        let program = r#"(enum Direction Forward Down Up)
(let commands
  [{Forward 5}
   {Down 5}])"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 1, 5);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        assert_eq!(hover["contents"], "commands : [{Direction Int}]");
    }

    #[test]
    fn test_wasm_lsp_hover_reports_enum_program_binding_and_lambda_parameter_types() {
        let program = "(enum Action North South East West Left Right Forward)\n(let rotate-right (lambda (degrees point) (let {x y} point) (cond (= (% degrees 360) 0) {x y} (= (% degrees 360) 90) {y (- 0 x)} (= (% degrees 360) 180) {(- 0 x) (- 0 y)} {(- 0 y) x})))\n(let {position heading} {{0 0} {1 0}})\n(let {x y} position)\n{x y}";
        for (character, expected) in [
            (5, "rotate-right : Int -> {Int Int} -> {Int Int}"),
            (28, "degrees : Int"),
            (36, "point : {Int Int}"),
        ] {
            let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 1, character);
            let hover: serde_json::Value =
                serde_json::from_str(&hover_json).expect("hover response should be valid JSON");
            assert_eq!(hover["contents"], expected, "at character {character}");
        }
    }

    #[test]
    fn test_wasm_lsp_build_info_identifies_the_current_artifact() {
        let info = crate::wasm_api::lsp_build_info();
        assert!(info.starts_with("Calque language server 0.1.0+"));
        assert_ne!(info, "Calque language server 0.1.0+");
    }

    #[test]
    fn test_wasm_lsp_hover_distinguishes_same_named_locals_in_if_branches() {
        let program = r#"(if true
  (block
    (let s { 1 2 }) nil)
  (block
    (let s { true false }) nil))"#;

        let int_hover: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 2, 9))
                .expect("integer-branch hover should be valid JSON");
        let bool_hover: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 4, 9))
                .expect("boolean-branch hover should be valid JSON");

        assert_eq!(int_hover["contents"], "s : {Int Int}");
        assert_eq!(bool_hover["contents"], "s : {Bool Bool}");
    }

    #[test]
    fn test_wasm_lsp_hover_user_fn_includes_effects_for_mutation() {
        let hover_json = crate::wasm_api::lsp_hover(
            "(let touch! (lambda xs (do (set! 0 1 xs) nil)))\ntouch!".to_string(),
            1,
            2,
        );
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("touch! : [Int] -> ()"),
            "expected touch hover type info, got: {}",
            contents
        );
        assert!(
            contents.contains("effects: mutate"),
            "expected touch hover to include mutate effect, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_io_composition_does_not_report_internal_mutation() {
        let program = "(let log! (comp Integer->String println!))\nlog!";
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 1, 2);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");
        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(contents.contains("effects: io"), "got: {}", contents);
        assert!(!contents.contains("mutate"), "got: {}", contents);
    }

    #[test]
    fn test_wasm_lsp_hover_io_wrapper_does_not_inherit_false_mutation() {
        let program = r#"(let log! (comp Integer->String println!))
(let search?! (lambda (target xs) (do (log! target) false)))
search?!"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 2, 3);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");
        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(contents.contains("effects: io"), "got: {}", contents);
        assert!(!contents.contains("mutate"), "got: {}", contents);
    }

    #[test]
    fn test_wasm_lsp_hover_nested_io_recursion_propagates_io_without_mutation() {
        let program = r#"(let log! (comp Integer->String println!))
(let search?! (lambda (target xs)
  (letrec bs?! (lambda (left right)
    (if (> left right) false
      (do
        (let idx (/ (+ left right) 2))
        (let current (get idx xs))
        (log! current)
        (if (= target current) true
          (if (> target current)
              (bs?! (+ idx 1) right)
              (bs?! left (- idx 1))))))))
  (bs?! 0 (- (length xs) 1))))
search?!"#;

        let search: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 1, 7))
                .expect("search hover should be valid JSON");
        let bs: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 2, 11))
                .expect("bs hover should be valid JSON");
        let search_contents = search["contents"].as_str().unwrap_or("");
        let bs_contents = bs["contents"].as_str().unwrap_or("");

        assert!(
            search_contents.contains("effects: io"),
            "got: {search_contents}"
        );
        assert!(
            !search_contents.contains("mutate"),
            "got: {search_contents}"
        );
        assert!(bs_contents.contains("effects: io"), "got: {bs_contents}");
        assert!(!bs_contents.contains("mutate"), "got: {bs_contents}");
    }

    #[test]
    fn test_wasm_lsp_hover_plain_named_function_reports_inferred_caller_mutation() {
        let program = r#"(let reverse-list-loop (lambda (xs)
  (do
    (pop-val! xs)
    xs)))
reverse-list-loop"#;
        let hover: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_hover(program.to_string(), 4, 5))
                .expect("hover response should be valid JSON");
        let contents = hover["contents"].as_str().unwrap_or("");

        assert!(contents.contains("effects: mutate"), "got: {contents}");
    }

    #[test]
    fn test_wasm_lsp_hover_alias_preserves_mutation_effect() {
        let program =
            "(let reverse-core! (lambda xs (do (set! 0 1 xs) nil)))\n(let reverse! reverse-core!)\nreverse!";
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 2, 3);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("effects: mutate"),
            "expected alias hover to include mutate effect, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_std_usage_includes_global_effects() {
        let hover_json = crate::wasm_api::lsp_hover("(reverse! [ 1 2 3 ])".to_string(), 0, 6);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("effects: mutate"),
            "expected std symbol usage hover to include mutate effect, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_std_local_mutating_function_includes_global_effects() {
        let hover_json = crate::wasm_api::lsp_hover("(map square [ 1 2 3 ])".to_string(), 0, 6);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(!contents.contains("mutate"), "got: {}", contents);
    }

    #[test]
    fn test_wasm_lsp_hover_std_alias_local_mutating_function_includes_global_effects() {
        let hover_json = crate::wasm_api::lsp_hover("(map square [ 1 2 3 ])".to_string(), 0, 2);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(!contents.contains("mutate"), "got: {}", contents);
    }

    #[test]
    fn test_wasm_lsp_hover_resolves_std_alias_effect_in_user_function() {
        let program = r#"(letrec pure/sum (lambda (xs s) (if (empty? xs) s (pure/sum (cdr xs) (+ (car xs) s)))))
(pure/sum [ 1 2 3 ] 0)"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 0, 9);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            !contents.contains("unknown-call"),
            "expected std alias empty? not to leak unknown-call, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_keeps_unknown_call_for_function_parameter() {
        let program = r#"(letrec pure/sum (lambda (xs s f) (if (f xs) s (pure/sum (cdr xs) (+ (car xs) s) f))))
(pure/sum [ 1 2 3 ] 0 empty?)"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 0, 9);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("unknown-call"),
            "expected function parameter call to keep unknown-call, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_local_mutation_is_not_an_observable_effect() {
        let hover_json = crate::wasm_api::lsp_hover(
            "(let fn (lambda xs (do (let out []) (push! 0 out) out)))\nfn".to_string(),
            1,
            1,
        );
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            !contents.contains("mutate"),
            "expected implementation-local mutation to be hidden, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_param_mutation_with_bang_is_mutate() {
        let hover_json = crate::wasm_api::lsp_hover(
            "(let append-ten! (lambda xs (push! 10 xs)))\nappend-ten!".to_string(),
            1,
            3,
        );
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("effects: mutate"),
            "expected parameter mutation classification, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_exempt_name_calling_impure_callee_is_mutate() {
        let hover_json = crate::wasm_api::lsp_hover(
            "(let _fn (lambda xs (reverse! xs)))\n_fn".to_string(),
            1,
            1,
        );
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("effects: mutate"),
            "expected external mutation classification via impure callee, got: {}",
            contents
        );
        assert!(
            !contents.contains("effects: local-mutate"),
            "expected not to classify as local-only mutation, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_string_literal_has_fenced_que_format() {
        let hover_json = crate::wasm_api::lsp_hover("\"dsadas\"".to_string(), 0, 2);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(contents, "[Char] length : 6 preview : \"dsadas\"");
    }

    #[test]
    fn test_wasm_lsp_hover_symbol_after_double_quote_char_literal_is_not_string() {
        let program = r#"(let quote '"')
(letrec parse-value
  (lambda (source i)
    i))
parse-value"#;
        let offset = program
            .rfind("parse-value")
            .expect("program should contain final parse-value");
        let pos = crate::lsp_native_core::byte_offset_to_position(program, offset);
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), pos.line, pos.character);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("parse-value :"),
            "expected symbol hover for parse-value, got: {}",
            contents
        );
        assert!(
            !contents.contains("[Char] length"),
            "char literal containing double quote should not start string hover, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_numeric_literal_shows_type_without_echo() {
        let hover_json = crate::wasm_api::lsp_hover("123".to_string(), 0, 1);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert_eq!(contents, "Int");
    }

    #[test]
    fn test_wasm_lsp_hover_zip_lambda_params_use_local_element_type_not_std_impl_param_type() {
        let program = r#"(let xs [ 1 2 3 4 ])
(|>
    { (|> xs (map identity) (sort <)) xs }
    (zip)
    (map (lambda { a b } (<> a b)))
)"#;

        let needle = "(<> a b)";
        let base = program
            .find(needle)
            .expect("program should contain comparison form");
        let a_off = base + needle.find('a').expect("comparison should contain 'a'");
        let b_off = base + needle.rfind('b').expect("comparison should contain 'b'");

        let a_pos = crate::lsp_native_core::byte_offset_to_position(program, a_off);
        let b_pos = crate::lsp_native_core::byte_offset_to_position(program, b_off);

        let a_hover_json =
            crate::wasm_api::lsp_hover(program.to_string(), a_pos.line, a_pos.character);
        let b_hover_json =
            crate::wasm_api::lsp_hover(program.to_string(), b_pos.line, b_pos.character);

        let a_hover: serde_json::Value =
            serde_json::from_str(&a_hover_json).expect("a hover response should be valid JSON");
        let b_hover: serde_json::Value =
            serde_json::from_str(&b_hover_json).expect("b hover response should be valid JSON");

        let a_contents = a_hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("a hover response should include string contents");
        let b_contents = b_hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("b hover response should include string contents");

        assert!(
            a_contents.contains("a : Int"),
            "expected a to resolve to element type Int, got: {}",
            a_contents
        );
        assert!(
            b_contents.contains("b : Int"),
            "expected b to resolve to element type Int, got: {}",
            b_contents
        );
        assert!(
            !a_contents.contains("a : ["),
            "expected a not to resolve to std zip impl vector param type, got: {}",
            a_contents
        );
        assert!(
            !b_contents.contains("b : ["),
            "expected b not to resolve to std zip impl vector param type, got: {}",
            b_contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_unused_lambda_params_do_not_leak_same_named_types_from_other_forms() {
        let program = r#"(let fn1 (lambda (a b c d)
  (let x (+ a b c))
  (let y (- a b c))
  (if (and d false) (* x y) -1)))
(let fn2 (lambda (a b c d x) 1))"#;

        let fn2_start = program
            .find("(let fn2")
            .expect("program should contain fn2");
        let fn2_slice = &program[fn2_start..];
        let params_rel = fn2_slice
            .find("(a b c d x)")
            .expect("fn2 params should exist");
        let a_off = fn2_start + params_rel + 1;
        let x_off = fn2_start + params_rel + "(a b c d ".len();

        let a_pos = crate::lsp_native_core::byte_offset_to_position(program, a_off);
        let x_pos = crate::lsp_native_core::byte_offset_to_position(program, x_off);

        let a_hover_json =
            crate::wasm_api::lsp_hover(program.to_string(), a_pos.line, a_pos.character);
        let x_hover_json =
            crate::wasm_api::lsp_hover(program.to_string(), x_pos.line, x_pos.character);

        let a_hover: serde_json::Value =
            serde_json::from_str(&a_hover_json).expect("a hover response should be valid JSON");
        let x_hover: serde_json::Value =
            serde_json::from_str(&x_hover_json).expect("x hover response should be valid JSON");

        let a_contents = a_hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("a hover response should include string contents");
        let x_contents = x_hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("x hover response should include string contents");

        assert!(
            a_contents.contains("a : T"),
            "expected fn2 parameter a to remain unconstrained, got: {}",
            a_contents
        );
        assert!(
            x_contents.contains("x : T"),
            "expected fn2 parameter x to remain unconstrained, got: {}",
            x_contents
        );
        assert!(
            !a_contents.contains("a : Int") && !a_contents.contains("a : Bool"),
            "expected fn2 parameter a not to leak fn1 types, got: {}",
            a_contents
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_reports_if_branch_type_mismatch() {
        let diagnostics_json = crate::wasm_api::lsp_diagnostics("(if true 8 2.)".to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");

        let has_branch_message = diagnostics
            .as_array()
            .map(|items| {
                items.iter().any(|item| {
                    item.get("message")
                        .and_then(|v| v.as_str())
                        .map(|msg| {
                            msg.contains(
                                "if branches must match: then branch is Int but else branch is Dec",
                            )
                        })
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        assert!(
            has_branch_message,
            "expected diagnostics to include branch mismatch detail, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_rejects_indirect_rc_cycle() {
        let source = r#"
            (let callbacks [])
            (let f (lambda () (length callbacks)))
            (let temporary [f])
            (push! (get 0 temporary) callbacks)
        "#;
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let has_cycle_error = diagnostics.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("compile-time RC cycle check"))
            })
        });
        assert!(
            has_cycle_error,
            "expected LSP to report the ownership-cycle error, got: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_collects_independent_top_level_type_errors() {
        let source = r#"
            (let first (+ true 1))
            (let uses-first (+ first 1))
            (let second (missing-name 2))
            (let good (+ 20 22))
        "#;
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let messages = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter_map(|item| item.get("message").and_then(|value| value.as_str()))
            .collect::<Vec<_>>();

        assert_eq!(
            messages.len(),
            2,
            "unexpected diagnostics: {diagnostics_json}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("expected Int but got Bool")),
            "missing first type error: {diagnostics_json}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("Undefined variable: missing-name")),
            "missing second type error: {diagnostics_json}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("Undefined variable: first")),
            "dependent diagnostic should be suppressed: {diagnostics_json}"
        );
    }

    #[test]
    fn test_type_inference_occurs_check_message_order() {
        let program = "(let v [])\n(push! v v)";
        let std_ast = crate::baked::load_ast();
        let wrapped = match &std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should parse with std")
            }
            _ => panic!("expected baked std ast to be an application"),
        };

        let err = crate::infer::infer_with_builtins_typed(
            &wrapped,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .map(|_| ())
        .expect_err("expected occurs check inference error");

        let lines: Vec<&str> = err.lines().collect();
        assert!(
            !lines.is_empty() && lines[0].starts_with("Occurs check failed: t"),
            "expected first line to be occurs-check message, got: {}",
            err
        );
        assert!(
            lines.last().copied() == Some("(push! v v)"),
            "expected source snippet to be last line, got: {}",
            err
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_occurs_check_summary_drops_snippet() {
        let diagnostics_json =
            crate::wasm_api::lsp_diagnostics("(let v [])\n(push! v v)".to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");

        let messages: Vec<&str> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter_map(|item| item.get("message").and_then(|v| v.as_str()))
            .collect();

        assert!(
            messages
                .iter()
                .any(|msg| msg.starts_with("Occurs check failed: t")),
            "expected occurs-check diagnostic, got: {}",
            diagnostics_json
        );
        assert!(
            messages.iter().all(|msg| !msg.contains("(push! v v)")),
            "expected summary label to drop trailing snippet, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_whitespace_is_empty() {
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(" \n\t  ".to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");

        let items = diagnostics
            .as_array()
            .expect("diagnostics response should be an array");
        assert!(
            items.is_empty(),
            "expected no diagnostics for whitespace-only text, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_warns_for_unproven_vector_access() {
        let source = "; use-strict-warnings!\n(let xs [1 2 3])\n(let i 10)\n(get i xs)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let warning = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .find(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))
            })
            .expect("unproven get should produce a static-analysis warning");
        assert_eq!(warning.get("severity"), Some(&serde_json::json!("warning")));
        assert_eq!(warning["range"]["start"]["line"], serde_json::json!(3));
    }

    #[test]
    fn test_wasm_lsp_errors_for_strict_error_directive() {
        let source = "; use-strict-errors!\n(let xs [1 2 3])\n(get 10 xs)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let finding = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .find(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))
            })
            .expect("unproven get should produce a static-analysis diagnostic");
        assert_eq!(finding.get("severity"), Some(&serde_json::json!("error")));
    }

    #[test]
    fn test_wasm_lsp_reports_forwarded_contract_violations() {
        let source = r#"; use-strict-warnings!
(let in-bounds? (lambda (i xs) (and (>= i 0) (< i (length xs)))))
(sig at (Int -> [Int] -> Int) (requires (in-bounds? i xs)))
(let at (lambda (i xs) (get i xs)))
(let invoke (lambda (f i xs) (f i xs)))
(let outer (lambda (f i xs) (invoke f i xs)))
(let apply-at (invoke at))
(outer at 99 [10 20 30])
(apply-at 99 [10 20 30])"#;
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let findings = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| {
                        message.contains("precondition definitely false for `at`")
                    })
            })
            .collect::<Vec<_>>();
        assert_eq!(findings.len(), 2, "got: {diagnostics_json}");
        assert!(findings
            .iter()
            .all(|finding| finding.get("severity") == Some(&serde_json::json!("warning"))));
    }

    #[test]
    fn test_wasm_lsp_empty_predicate_proves_only_its_false_branch() {
        let source = "; use-strict-warnings!\n(sig f ([Int] -> Int))\n(let f (lambda (xs)\n  (block\n    (if (empty? xs) 0 (car xs))\n    (car xs))))\n(f [7])";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let nonempty_warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("vector may be empty"))
            })
            .collect();
        assert_eq!(nonempty_warnings.len(), 1, "{diagnostics_json}");
        assert_eq!(
            nonempty_warnings[0]["range"]["start"]["line"],
            serde_json::json!(5),
            "only the unguarded final car should warn: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_keeps_identical_unsafe_occurrences_distinct() {
        let source = "; use-strict-warnings!\n(sig f ([Int] -> Int))\n(let f (lambda (xs)\n  (block\n    (car xs)\n    (car xs))))\n(f [7])";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let nonempty_warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("vector may be empty"))
            })
            .collect();
        assert_eq!(nonempty_warnings.len(), 2, "{diagnostics_json}");
        assert_eq!(
            nonempty_warnings
                .iter()
                .map(|warning| warning["range"]["start"]["line"].clone())
                .collect::<Vec<_>>(),
            vec![serde_json::json!(4), serde_json::json!(5)],
            "each unsafe source occurrence needs its own warning: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_keeps_identical_unsafe_division_occurrences_distinct() {
        let source = "; use-strict-warnings!\n(sig f (Int -> Int))\n(let f (lambda (n)\n  (block\n    (/ 12 n)\n    (/ 12 n))))\n(f 4)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let division_warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("divisor may be zero"))
            })
            .collect();
        assert_eq!(division_warnings.len(), 2, "{diagnostics_json}");
        assert_eq!(
            division_warnings
                .iter()
                .map(|warning| warning["range"]["start"]["line"].clone())
                .collect::<Vec<_>>(),
            vec![serde_json::json!(4), serde_json::json!(5)],
            "each unsafe division needs one warning at its own source occurrence: {diagnostics_json}"
        );
    }

    #[test]
    fn collection_bounds_reach_callbacks_only_while_valid() {
        for mode in ["warnings", "errors"] {
            let check = |body: &str| {
                let source = format!("; use-strict-{mode}!\n{body}");
                crate::wasm_api::lsp_diagnostics(source)
            };
            for body in [
                "(let xs (range 1 346))\n(map (lambda (x) (* x x)) xs)",
                "(map square (range -46340 46340))",
                "(let xs [-46340 0 46340]) (map square xs)",
                "(map square (filter even? (range/inclusive 1 346)))",
                "(map (lambda (x) (/ 8 x)) (range 1 346))",
            ] {
                assert_eq!(check(body), "[]", "{body}");
            }
            for body in [
                "(map square (range 1 46341))",
                "(map (lambda (x) (* x x)) [-46341 0])",
                "(let f (lambda (x) (map square [x 1]))) (f 50000)",
                "(let range (lambda (a b) [50000])) (map square (range 1 3))",
                "(let xs (range 1 3)) (push! 50000 xs) (map square xs)",
                "(let xs [1 2]) (let ys xs) (set! 1 50000 ys) (map square xs)",
                "(let xs [1 2]) (map (lambda (x) (block (set! 1 50000 xs) (* x x))) xs)",
            ] {
                let result = check(body);
                assert!(result.contains("overflow"), "{body}: {result}");
            }
            assert!(check("(map (lambda (x) (/ 8 x)) [0 1 2])").contains("zero"));
        }
    }

    #[test]
    fn pipeline_callback_safety_survives_forwarding_lambdas() {
        for (callback, target) in [
            ("square", "(map square)"),
            ("(lambda (x) (square x))", "(square x)"),
        ] {
            for (mode, severity) in [("warnings", "warning"), ("errors", "error")] {
                let source = format!(
                    r#"; use-strict-{mode}!
(let input "1 2 3 4 5 6 7 8")

(|> input
  (split " ")
  (map String->Integer)
  (filter even?)
  (map {callback}) ; unsafe
  (sum))"#
                );
                let json = crate::wasm_api::lsp_diagnostics(source.clone());
                let items: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(items.as_array().unwrap().len(), 1, "{json}");
                assert_eq!(items[0]["severity"], severity);
                assert!(json.contains("Int overflow/underflow"), "{json}");
                let column = source.lines().nth(7).unwrap().find(target).unwrap();
                assert_eq!(
                    items[0]["range"],
                    serde_json::json!({
                        "start": {"line": 7, "character": column},
                        "end": {"line": 7, "character": column + target.len()}
                    }),
                    "{json}"
                );
                let safe = source.replace("even?", "(lambda (v) (*/safe? v v))");
                assert_eq!(crate::wasm_api::lsp_diagnostics(safe), "[]");
            }
        }
    }

    #[test]
    fn test_wasm_lsp_maps_higher_order_callback_warnings_to_each_map_call() {
        let source = "; use-strict-warnings!\n(block\n  (map car [[1] []])\n  (map car [[2] []]))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let callback_warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("vector may be empty"))
            })
            .collect();
        assert_eq!(callback_warnings.len(), 2, "{diagnostics_json}");
        assert_eq!(
            callback_warnings
                .iter()
                .map(|warning| warning["range"]["start"]["line"].clone())
                .collect::<Vec<_>>(),
            vec![serde_json::json!(2), serde_json::json!(3)],
            "each higher-order callback warning should map to its own map call: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_table_membership_proves_get_unsafe_and_warns_without_it() {
        let guarded = "; use-strict-warnings!\n(let table (Table/new))\n(Table/set! \"answer\" 42 table)\n(if (Table/has? \"answer\" table)\n  (Table/get-unsafe \"answer\" table)\n  0)";
        let guarded_json = crate::wasm_api::lsp_diagnostics(guarded.to_string());
        assert!(
            !guarded_json.contains("key may be absent"),
            "membership guard should prove lookup safe: {guarded_json}"
        );

        let unsafe_source =
            "; use-strict-warnings!\n(let table (Table/new))\n(Table/get-unsafe \"answer\" table)";
        let unsafe_json = crate::wasm_api::lsp_diagnostics(unsafe_source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&unsafe_json).expect("diagnostics should be valid JSON");
        let warning = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .find(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("key may be absent"))
            })
            .expect("unguarded Table/get-unsafe should warn: {unsafe_json}");
        assert_eq!(warning["range"]["start"]["line"], serde_json::json!(2));

        let removed = "; use-strict-warnings!\n(let table (Table/new))\n(Table/set! \"answer\" 42 table)\n(Table/remove! \"answer\" table)\n(Table/get-unsafe \"answer\" table)";
        let removed_json = crate::wasm_api::lsp_diagnostics(removed.to_string());
        assert!(
            removed_json.contains("key may be absent"),
            "removing a known key must invalidate its lookup proof: {removed_json}"
        );

        let equivalent_guard = "; use-strict-warnings!\n(let table (Table/new))\n(let key \"answer\")\n(if (Table/has? key table)\n  (Table/get-unsafe \"answer\" table)\n  0)";
        let equivalent_guard_json = crate::wasm_api::lsp_diagnostics(equivalent_guard.to_string());
        assert!(
            !equivalent_guard_json.contains("key may be absent"),
            "immutable key aliases should match their value in a membership guard: {equivalent_guard_json}"
        );

        let equivalent_removal = "; use-strict-warnings!\n(let table (Table/new))\n(Table/set! \"answer\" 42 table)\n(let key \"answer\")\n(Table/remove! key table)\n(Table/get-unsafe \"answer\" table)";
        let equivalent_removal_json =
            crate::wasm_api::lsp_diagnostics(equivalent_removal.to_string());
        assert!(
            equivalent_removal_json.contains("key may be absent"),
            "equivalent key removal must invalidate its lookup proof: {equivalent_removal_json}"
        );

        let captured_removal = "; use-strict-warnings!\n(let table (Table/new))\n(Table/set! \"answer\" 42 table)\n(let erase (lambda () (Table/remove! \"answer\" table)))\n(erase)\n(Table/get-unsafe \"answer\" table)";
        let captured_removal_json = crate::wasm_api::lsp_diagnostics(captured_removal.to_string());
        assert!(
            captured_removal_json.contains("key may be absent"),
            "a captured table mutation must invalidate caller membership facts: {captured_removal_json}"
        );

        let stale_boolean = "; use-strict-warnings!\n(let table (Table/new))\n(Table/set! \"answer\" 42 table)\n(let exists (Table/has? \"answer\" table))\n(Table/remove! \"answer\" table)\n(if exists (Table/get-unsafe \"answer\" table) 0)";
        let stale_boolean_json = crate::wasm_api::lsp_diagnostics(stale_boolean.to_string());
        assert!(
            stale_boolean_json.contains("key may be absent"),
            "a saved has? result must not prove a lookup after mutation: {stale_boolean_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_checks_callable_references_partial_applications_and_wrappers() {
        let cases = [
            (
                "; use-strict-warnings!\n(last [])",
                "precondition definitely false for `last`",
            ),
            (
                "; use-strict-warnings!\n(Matrix/for/i (lambda (cell y x) cell) [])",
                "precondition definitely false for `Matrix/for/i`",
            ),
            (
                "; use-strict-warnings!\n(at -4 [1 2 3])",
                "precondition definitely false for `at`",
            ),
            (
                "; use-strict-warnings!\n(every? car [[true] [] [true]])",
                "vector may be empty",
            ),
            (
                "; use-strict-warnings!\n(map (% 12) [2 0 4])",
                "divisor may be zero",
            ),
            (
                "; use-strict-warnings!\n(let head car)\n(map head [[1] [] [3]])",
                "vector may be empty",
            ),
        ];
        for (source, expected) in cases {
            let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
            let diagnostics: serde_json::Value =
                serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
            assert!(
                diagnostics
                    .as_array()
                    .expect("diagnostics should be an array")
                    .iter()
                    .any(|item| {
                        item.get("message")
                            .and_then(|value| value.as_str())
                            .is_some_and(|message| message.contains(expected))
                    }),
                "missing `{expected}` for {source}: {diagnostics_json}"
            );
        }

        let range_source = "; use-strict-warnings!\n(let xs (range 1 3))\n(first xs)";
        let range_diagnostics = crate::wasm_api::lsp_diagnostics(range_source.to_string());
        let range_diagnostics: serde_json::Value = serde_json::from_str(&range_diagnostics)
            .expect("range diagnostics should be valid JSON");
        assert!(
            range_diagnostics
                .as_array()
                .expect("range diagnostics should be an array")
                .is_empty(),
            "a nonempty literal range should satisfy `first`: {range_diagnostics}"
        );

        let indexed_range_source = "; use-strict-warnings!\n(let xs (range 1 10))\n(get 5 xs)";
        let indexed_range_diagnostics =
            crate::wasm_api::lsp_diagnostics(indexed_range_source.to_string());
        let indexed_range_diagnostics: serde_json::Value =
            serde_json::from_str(&indexed_range_diagnostics)
                .expect("indexed range diagnostics should be valid JSON");
        assert!(
            indexed_range_diagnostics
                .as_array()
                .expect("indexed range diagnostics should be an array")
                .is_empty(),
            "an exact literal range length should prove an indexed access: {indexed_range_diagnostics}"
        );

        let inclusive_source = "; use-strict-warnings!\n(let xs (range/inclusive 1 3))\n(first xs)";
        let inclusive_diagnostics = crate::wasm_api::lsp_diagnostics(inclusive_source.to_string());
        let inclusive_diagnostics: serde_json::Value = serde_json::from_str(&inclusive_diagnostics)
            .expect("inclusive-range diagnostics should be valid JSON");
        assert!(
            inclusive_diagnostics
                .as_array()
                .expect("inclusive-range diagnostics should be an array")
                .is_empty(),
            "a nonempty inclusive range should satisfy `first`: {inclusive_diagnostics}"
        );

        let exclusive_source = "; use-strict-warnings!\n(let xs (range/exclusive 1 3))\n(first xs)";
        let exclusive_diagnostics = crate::wasm_api::lsp_diagnostics(exclusive_source.to_string());
        let exclusive_diagnostics: serde_json::Value = serde_json::from_str(&exclusive_diagnostics)
            .expect("exclusive-range diagnostics should be valid JSON");
        assert!(
            exclusive_diagnostics
                .as_array()
                .expect("exclusive-range diagnostics should be an array")
                .is_empty(),
            "a nonempty exclusive range should satisfy `first`: {exclusive_diagnostics}"
        );

        let empty_exclusive_source =
            "; use-strict-warnings!\n(let xs (range/exclusive 3 3))\n(first xs)";
        let empty_exclusive_diagnostics =
            crate::wasm_api::lsp_diagnostics(empty_exclusive_source.to_string());
        let empty_exclusive_diagnostics: serde_json::Value =
            serde_json::from_str(&empty_exclusive_diagnostics)
                .expect("empty exclusive-range diagnostics should be valid JSON");
        assert!(
            empty_exclusive_diagnostics
                .as_array()
                .expect("empty exclusive-range diagnostics should be an array")
                .iter()
                .any(|diagnostic| diagnostic
                    .get("message")
                    .and_then(|message| message.as_str())
                    .is_some_and(
                        |message| message.contains("precondition definitely false for `first`")
                    )),
            "an empty exclusive range must not satisfy `first`: {empty_exclusive_diagnostics}"
        );

        let decimal_source = "; use-strict-warnings!\n(let xs (range/dec 1 3))\n(first xs)";
        let decimal_diagnostics = crate::wasm_api::lsp_diagnostics(decimal_source.to_string());
        let decimal_diagnostics: serde_json::Value = serde_json::from_str(&decimal_diagnostics)
            .expect("decimal-range diagnostics should be valid JSON");
        assert!(
            decimal_diagnostics
                .as_array()
                .expect("decimal-range diagnostics should be an array")
                .is_empty(),
            "a nonempty decimal range should satisfy `first`: {decimal_diagnostics}"
        );

        let filter_contract_source = r#"; use-strict-warnings!
(sig keep-positive
  ([Int] -> [Int])
  (ensures (<= (length result) (length xs))))
(let keep-positive
  (lambda (xs)
    (filter (lambda (x) (> x 0)) xs)))
(keep-positive [1 -1 2])"#;
        let filter_contract_diagnostics =
            crate::wasm_api::lsp_diagnostics(filter_contract_source.to_string());
        let filter_contract_diagnostics: serde_json::Value =
            serde_json::from_str(&filter_contract_diagnostics)
                .expect("filter contract diagnostics should be valid JSON");
        assert!(
            filter_contract_diagnostics
                .as_array()
                .expect("filter contract diagnostics should be an array")
                .is_empty(),
            "filter's verified contract should compose: {filter_contract_diagnostics}"
        );

        let selection_contract_source = r#"; use-strict-warnings!
(sig discard-positive
  ([Int] -> [Int])
  (ensures (<= (length result) (length xs))))
(let discard-positive
  (lambda (xs)
    (exclude (lambda (x) (> x 0)) xs)))
(sig keep-even-index
  ([Int] -> [Int])
  (ensures (<= (length result) (length xs))))
(let keep-even-index
  (lambda (xs)
    (filter/i (lambda (x i) (= (% i 2) 0)) xs)))
 (sig select-positive
  ([Int] -> [Int])
  (ensures (<= (length result) (length xs))))
(let select-positive
  (lambda (xs)
    (select (lambda (x) (> x 0)) xs)))
(sig without-last
  ([Int] -> [Int])
  (ensures (<= (length result) (length xs))))
(let without-last
  (lambda (xs)
    (drop/last 1 xs)))
(sig without-first
  ([Int] -> [Int])
  (requires (> (length xs) 0))
  (ensures (= (length result) (- (length xs) 1))))
(let without-first
  (lambda (xs)
    (drop/first 1 xs)))
(sig prefix-one
  ([Int] -> [Int])
  (requires (> (length xs) 0))
  (ensures (= (length result) 1)))
(let prefix-one
  (lambda (xs)
    (take/first 1 xs)))
(sig suffix-one
  ([Int] -> [Int])
  (requires (> (length xs) 0))
  (ensures (= (length result) 1)))
(let suffix-one
  (lambda (xs)
    (take/last 1 xs)))
[(discard-positive [1 -1 2])
 (keep-even-index [1 2 3])
 (select-positive [1 -1 2])
 (without-last [1 2 3])
 (without-first [1 2 3])
 (prefix-one [1 2 3])
 (suffix-one [1 2 3])]"#;
        let selection_contract_diagnostics =
            crate::wasm_api::lsp_diagnostics(selection_contract_source.to_string());
        let selection_contract_diagnostics: serde_json::Value =
            serde_json::from_str(&selection_contract_diagnostics)
                .expect("selection contract diagnostics should be valid JSON");
        assert!(
            selection_contract_diagnostics
                .as_array()
                .expect("selection contract diagnostics should be an array")
                .is_empty(),
            "selection contracts should compose: {selection_contract_diagnostics}"
        );

        let take_first_source = "; use-strict-warnings!\n(first (take/first 1 [7 8]))";
        let take_first_diagnostics =
            crate::wasm_api::lsp_diagnostics(take_first_source.to_string());
        let take_first_diagnostics: serde_json::Value =
            serde_json::from_str(&take_first_diagnostics)
                .expect("take/first diagnostics should be valid JSON");
        assert!(
            take_first_diagnostics
                .as_array()
                .expect("take/first diagnostics should be an array")
                .is_empty(),
            "take/first's exact contract should satisfy `first`: {take_first_diagnostics}"
        );

        let slice_source = "; use-strict-warnings!\n(first (slice 1 3 [7 8 9]))";
        let slice_diagnostics = crate::wasm_api::lsp_diagnostics(slice_source.to_string());
        let slice_diagnostics: serde_json::Value = serde_json::from_str(&slice_diagnostics)
            .expect("slice diagnostics should be valid JSON");
        assert!(
            slice_diagnostics
                .as_array()
                .expect("slice diagnostics should be an array")
                .is_empty(),
            "slice's exact contract should satisfy `first`: {slice_diagnostics}"
        );

        let take_last_source = "; use-strict-warnings!\n(first (take/last 1 [7 8]))";
        let take_last_diagnostics = crate::wasm_api::lsp_diagnostics(take_last_source.to_string());
        let take_last_diagnostics: serde_json::Value = serde_json::from_str(&take_last_diagnostics)
            .expect("take/last diagnostics should be valid JSON");
        assert!(
            take_last_diagnostics
                .as_array()
                .expect("take/last diagnostics should be an array")
                .is_empty(),
            "take/last's exact contract should satisfy `first`: {take_last_diagnostics}"
        );

        let drop_first_source = "; use-strict-warnings!\n(first (drop/first 1 [7 8]))";
        let drop_first_diagnostics =
            crate::wasm_api::lsp_diagnostics(drop_first_source.to_string());
        let drop_first_diagnostics: serde_json::Value =
            serde_json::from_str(&drop_first_diagnostics)
                .expect("drop/first diagnostics should be valid JSON");
        assert!(
            drop_first_diagnostics
                .as_array()
                .expect("drop/first diagnostics should be an array")
                .is_empty(),
            "drop/first's exact contract should satisfy `first`: {drop_first_diagnostics}"
        );

        let drop_last_source = "; use-strict-warnings!\n(first (drop/last 1 [7 8]))";
        let drop_last_diagnostics = crate::wasm_api::lsp_diagnostics(drop_last_source.to_string());
        let drop_last_diagnostics: serde_json::Value = serde_json::from_str(&drop_last_diagnostics)
            .expect("drop/last diagnostics should be valid JSON");
        assert!(
            drop_last_diagnostics
                .as_array()
                .expect("drop/last diagnostics should be an array")
                .is_empty(),
            "drop/last's in-range branch should satisfy `first`: {drop_last_diagnostics}"
        );

        let empty_drop_last_source = "; use-strict-warnings!\n(first (drop/last 3 [7 8]))";
        let empty_drop_last_diagnostics =
            crate::wasm_api::lsp_diagnostics(empty_drop_last_source.to_string());
        let empty_drop_last_diagnostics: serde_json::Value =
            serde_json::from_str(&empty_drop_last_diagnostics)
                .expect("empty drop/last diagnostics should be valid JSON");
        assert!(
            empty_drop_last_diagnostics
                .as_array()
                .expect("empty drop/last diagnostics should be an array")
                .iter()
                .any(|diagnostic| diagnostic
                    .get("message")
                    .and_then(|message| message.as_str())
                    .is_some_and(
                        |message| message.contains("precondition definitely false for `first`")
                    )),
            "drop/last's clipped branch must expose an empty result: {empty_drop_last_diagnostics}"
        );
    }

    #[test]
    fn test_higher_order_shape_contracts_require_nonmutating_callbacks() {
        let mutating_callback = r#"; use-strict-warnings!
(sig rv
  ([Int] -> [Int])
  (ensures (= (length result) (length xs))))
(let rv
  (lambda (xs)
    (map
      (lambda (x)
        (when (= x 3)
          (pop! xs))
        x)
      xs)))
(rv [1 2 3])"#;
        let diagnostics = crate::wasm_api::lsp_diagnostics(mutating_callback.to_string());
        assert!(
            diagnostics.contains("postcondition not proven"),
            "a callback that mutates its traversed collection must not earn a length contract: {diagnostics}"
        );

        let pure_callback = r#"; use-strict-warnings!
(sig rv
  ([Int] -> [Int])
  (ensures (= (length result) (length xs))))
(let rv (lambda (xs) (map (lambda (x) x) xs)))
(rv [1 2 3])"#;
        let diagnostics = crate::wasm_api::lsp_diagnostics(pure_callback.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics).expect("diagnostics should be valid JSON");
        assert!(
            diagnostics
                .as_array()
                .expect("diagnostics should be an array")
                .is_empty(),
            "a pure callback should retain map's length relation: {diagnostics}"
        );

        let indexed_mutation = r#"; use-strict-warnings!
(let xs [1 2])
(map/i (lambda (x i) (pop! xs) x) xs)
(get 1 xs)"#;
        let diagnostics = crate::wasm_api::lsp_diagnostics(indexed_mutation.to_string());
        assert!(
            diagnostics.contains("index not proven safe"),
            "an indexed callback mutation must invalidate later bounds facts: {diagnostics}"
        );
    }

    #[test]
    fn test_matrix_for_i_accepts_ragged_rows() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let source = r#"(Matrix/for/i (lambda (cell row column) nil) [[1 2] [3]])"#;
        let wat = compile_std_program_to_wat(source, true);
        assert_eq!(
            run_external_wat(&wat).expect("ragged matrix should run"),
            "[[1 2] [3]]"
        );
    }

    #[test]
    fn selection_refines_higher_order_callbacks() {
        fn check(body: &str, helpers: &str, expected: Option<&str>) {
            let source =
                format!("; use-strict-warnings!\n{helpers}\n(let f (lambda (xs) {body}))\n(f [1 2 3])");
            let diagnostics = crate::wasm_api::lsp_diagnostics(source);
            let items: serde_json::Value = serde_json::from_str(&diagnostics).unwrap();
            match expected {
                None => assert!(
                    items.as_array().unwrap().is_empty(),
                    "{body}: {diagnostics}"
                ),
                Some(message) => assert!(diagnostics.contains(message), "{body}: {diagnostics}"),
            }
        }

        check(
            "(|> xs (select (lambda (x) (*/safe? x x))) (map square))",
            "",
            None,
        );
        let helpers = r#"
            (let fits? (lambda (n) (*/safe? n n)))
            (sig checked (Int -> Int) (requires (*/safe? v v)))
            (let checked (lambda (v) (* v v)))
        "#;
        for body in [
            "(let keep select) (let ys (keep fits? xs)) (map checked ys)",
            "(let transform map) (transform checked (select fits? xs))",
            "(let keep (select fits?)) (map square (keep xs))",
            "(let ok (lambda (v) (*/safe? v v))) (map square (select ok xs))",
            "(let ys (select fits? xs)) (if (> (length ys) 0) (do (let n (get 0 ys)) (* n n)) 0)",
            "(let ys (select (lambda (v) (>= v 0)) xs)) (map square (select (lambda (v) (< v 10)) ys))",
            "(let ys (exclude (lambda (v) (= v 0)) xs)) (map (/ 12) ys)",
        ] {
            check(body, helpers, None);
        }
        check(
            "(map square (kept xs))",
            "(let kept (lambda (vs) (select (lambda (v) (and (>= v 0) (< v 10))) vs)))",
            None,
        );
        let positive = r#"
            (sig divide (Int -> Int) (requires (> v 0)))
            (let divide (lambda (v) (/ 12 v)))
        "#;
        check(
            "(map divide (select (lambda (v) (> v 2)) xs))",
            positive,
            None,
        );
        check(
            "(map divide (select (lambda (v) (>= v 0)) xs))",
            positive,
            Some("precondition"),
        );
        for body in [
            "(map square (select (lambda (v) (> v 0)) xs))",
            "(let ys (select fits? xs)) (push! 50000 ys) (map square ys)",
            "(let ys (select fits? xs)) (let alias ys) (push! 50000 alias) (map square ys)",
            "(map square (map (lambda (v) 50000) (select fits? xs)))",
            "(let keep (lambda (p vs) vs)) (map square (keep fits? xs))",
            "(let transform map) (transform square xs)",
            "(map (lambda (x) (map square xs)) (select fits? xs))",
        ] {
            check(body, helpers, Some("overflow"));
        }
    }

    #[test]
    fn test_wasm_lsp_carries_filter_predicates_through_composed_callbacks() {
        let source = "; use-strict-warnings!\n(let solve (comp (map car) (exclude empty?)))\n(solve [[1] [] [3]])";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        assert!(
            diagnostics
                .as_array()
                .expect("diagnostics should be an array")
                .iter()
                .all(|item| {
                    item.get("message")
                        .and_then(|value| value.as_str())
                        .is_none_or(|message| !message.contains("vector may be empty"))
                }),
            "exclude empty? must prove that each mapped element is nonempty: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_shadowed_filter_does_not_claim_nonempty_elements() {
        let source = "; use-strict-warnings!\n(let filter (lambda fn xs xs))\n(let solve (comp (filter empty?) (map (comp car fst car))))\n(solve [[{[1] 2}]])";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let nonempty_warnings = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("vector may be empty"))
            })
            .count();
        assert_eq!(nonempty_warnings, 2, "{diagnostics_json}");
    }

    #[test]
    fn test_wasm_lsp_shadowed_exclude_loses_its_element_refinement() {
        let source = "; use-strict-warnings!\n(let exclude (lambda fn xs xs))\n(map car (exclude empty? [[1] []]))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        assert!(
            diagnostics_json.contains("vector may be empty"),
            "a user redefinition must not inherit the bundled exclude contract: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_static_analysis_is_off_without_directive() {
        let source = "(let xs [1 2 3])\n(let i 10)\n(get i xs)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        assert!(diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .all(|item| item
                .get("message")
                .and_then(|value| value.as_str())
                .is_none_or(|message| !message.contains("index not proven safe"))));
    }

    #[test]
    fn test_wasm_lsp_reports_all_unproven_vector_accesses() {
        let source = "; use-strict-warnings!\n(let xs [1])\n(let ys [2])\n(let i 0)\n(let j 0)\n(get i xs)\n(get j ys)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))
            })
            .collect();
        assert_eq!(warnings.len(), 2, "{diagnostics_json}");
        assert!(warnings
            .iter()
            .all(|warning| warning.get("severity") == Some(&serde_json::json!("warning"))));
    }

    #[test]
    fn test_wasm_lsp_static_warning_maps_block_renamed_binding_to_source() {
        let source = "; use-strict-warnings!\n(let f (lambda (xs)\n  (block\n    (let index 0)\n    (get index xs))))\n(let xs2 [])\n(let index2 0)\n(if (> (length xs2) index2) (get 0 xs2) -1)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| {
                item.get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))
            })
            .collect();
        assert_eq!(warnings.len(), 1, "{diagnostics_json}");
        assert_eq!(
            warnings[0]["message"],
            serde_json::json!("index not proven safe: `(get index xs)`")
        );
        assert!(!diagnostics_json.contains("__block_"), "{diagnostics_json}");
        assert_eq!(warnings[0]["range"]["start"]["line"], serde_json::json!(4));
        assert_eq!(warnings[0]["range"]["end"]["line"], serde_json::json!(4));
    }

    #[test]
    fn test_wasm_lsp_destructuring_warning_points_to_source_pattern() {
        let source = "; use-strict-warnings!\n(let fn (lambda [x . xs] x))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| item.get("severity") == Some(&serde_json::json!("warning")))
            .collect();
        assert!(!warnings.is_empty(), "{diagnostics_json}");
        assert!(!diagnostics_json.contains("_args"), "{diagnostics_json}");
        assert!(
            warnings.iter().all(|warning| {
                warning["range"]["start"]["line"] == serde_json::json!(1)
                    && warning["range"]["start"]["character"]
                        .as_u64()
                        .is_some_and(|character| character >= 16)
            }),
            "{diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_let_destructuring_warning_points_to_source_pattern() {
        let source = "; use-strict-warnings!\n(let values [])\n(let [x . xs] values)\nx";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let warnings: Vec<_> = diagnostics
            .as_array()
            .expect("diagnostics should be an array")
            .iter()
            .filter(|item| item.get("severity") == Some(&serde_json::json!("warning")))
            .collect();
        assert!(!warnings.is_empty(), "{diagnostics_json}");
        assert!(
            warnings.iter().all(|warning| {
                warning["range"]["start"]["line"] == serde_json::json!(2)
                    && warning["range"]["start"]["character"] == serde_json::json!(5)
            }),
            "{diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_infers_matrix_bounds_contract_without_warning() {
        let source = "; use-strict-warnings!\n(let m [[1 3] [2]])\n(let x 1)\n(let y 1)\n(if (Matrix/in-bounds? x y m) (get m x y) -1)";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        assert!(
            diagnostics
                .as_array()
                .expect("diagnostics should be an array")
                .iter()
                .all(|item| !item
                    .get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))),
            "matrix predicate should prove both accesses: {diagnostics_json}"
        );
    }

    #[test]
    fn test_wasm_lsp_accepts_negated_bounds_guard_in_else_branch() {
        let source =
            "; use-strict-warnings!\n(let xs [1 2 3])\n(let i 1)\n(if (or false (not (in-bounds? i xs))) 0 (get i xs))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(source.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        assert!(
            diagnostics
                .as_array()
                .expect("diagnostics should be an array")
                .iter()
                .all(|item| !item
                    .get("message")
                    .and_then(|value| value.as_str())
                    .is_some_and(|message| message.contains("index not proven safe"))),
            "guarded access should not warn: {diagnostics_json}"
        );
    }

    #[test]
    fn test_lsp_top_level_ranges_ignore_parens_inside_char_literals() {
        let program =
            "(let solve (lambda input (- (count/char '(' input) (count/char ')' input))))\n(solve \"())\")\n";
        let ranges = crate::lsp_native_core::top_level_form_ranges(program);
        assert_eq!(
            ranges.len(),
            2,
            "expected two top-level forms, got: {:?}",
            ranges
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_char_literals_with_parens_do_not_crash() {
        let program =
            "(let solve (lambda input (- (count/char '(' input) (count/char ')' input))))\n(solve \"())\")\n";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        assert!(
            diagnostics.is_array(),
            "expected diagnostics array, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_scope_fallback_avoids_outer_loop_condition() {
        let program =
            "(let fn (lambda x (get x)))\n\n(integer x 1)\n(while (< (get x) 10) (do\n (match? (get x) \"10\")\n(&alter! x (+ (&get x) 1))))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let items = diagnostics
            .as_array()
            .expect("diagnostics response should be an array");

        assert!(
            !items.is_empty(),
            "expected at least one diagnostic, got: {}",
            diagnostics_json
        );

        let loop_condition_pos = (3u64, 9u64);
        let match_scope_pos = (4u64, 14u64);
        let mut hits_match_scope = false;

        for item in items {
            let range = item.get("range").expect("diagnostic should include range");
            let start = range.get("start").expect("range should include start");
            let end = range.get("end").expect("range should include end");
            let sl = start
                .get("line")
                .and_then(|v| v.as_u64())
                .expect("start.line should be u64");
            let sc = start
                .get("character")
                .and_then(|v| v.as_u64())
                .expect("start.character should be u64");
            let el = end
                .get("line")
                .and_then(|v| v.as_u64())
                .expect("end.line should be u64");
            let ec = end
                .get("character")
                .and_then(|v| v.as_u64())
                .expect("end.character should be u64");

            let contains = |line: u64, ch: u64| {
                let after_start = line > sl || (line == sl && ch >= sc);
                let before_end = line < el || (line == el && ch < ec);
                after_start && before_end
            };

            assert!(
                !contains(loop_condition_pos.0, loop_condition_pos.1),
                "diagnostic should not include outer loop condition site, got: {}",
                diagnostics_json
            );
            if contains(match_scope_pos.0, match_scope_pos.1) {
                hits_match_scope = true;
            }
        }

        assert!(
            hits_match_scope,
            "expected at least one diagnostic to cover lambda/match? scope, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_scope_path_keeps_get_error_in_fn_only() {
        let program =
            "(let fn (lambda x (get 's' x)))\n\n(integer x 1)\n(while (< (get x) 10) (do\n    (match? (Integer->String (get x)) \"10\")\n(&alter! x (+ (&get x) 1))))";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let items = diagnostics
            .as_array()
            .expect("diagnostics response should be an array");

        assert!(
            !items.is_empty(),
            "expected at least one diagnostic, got: {}",
            diagnostics_json
        );

        for item in items {
            let message = item
                .get("message")
                .and_then(|v| v.as_str())
                .expect("diagnostic should include message");
            assert!(
                message.contains("Cannot unify")
                    || message.contains("Argument ")
                    || message.contains("get index expected Int"),
                "expected type error diagnostic, got: {}",
                diagnostics_json
            );

            let start_line = item
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
                .expect("diagnostic should include range.start.line");
            let end_line = item
                .get("range")
                .and_then(|r| r.get("end"))
                .and_then(|e| e.get("line"))
                .and_then(|v| v.as_u64())
                .expect("diagnostic should include range.end.line");

            assert_eq!(
                start_line, 0,
                "diagnostic should be scoped to fn form only, got: {}",
                diagnostics_json
            );
            assert_eq!(
                end_line, 0,
                "diagnostic should be scoped to fn form only, got: {}",
                diagnostics_json
            );
        }
    }

    #[test]
    fn test_wasm_lsp_diagnostics_empty_application_scoped_to_its_top_form() {
        let program =
            "(let fn1 (lambda x x))\n(let fn2 (lambda x x))\n() ; Error!: Empty application";
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let items = diagnostics
            .as_array()
            .expect("diagnostics response should be an array");

        assert_eq!(
            items.len(),
            1,
            "expected a single scoped diagnostic, got: {}",
            diagnostics_json
        );
        let item = &items[0];
        let start_line = item
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .expect("diagnostic should include range.start.line");
        let end_line = item
            .get("range")
            .and_then(|r| r.get("end"))
            .and_then(|e| e.get("line"))
            .and_then(|v| v.as_u64())
            .expect("diagnostic should include range.end.line");
        let message = item
            .get("message")
            .and_then(|v| v.as_str())
            .expect("diagnostic should include message");

        assert_eq!(
            start_line, 2,
            "expected empty application error on third form, got: {}",
            diagnostics_json
        );
        assert_eq!(
            end_line, 2,
            "expected empty application error on third form, got: {}",
            diagnostics_json
        );
        assert!(
            message.contains("Empty application"),
            "expected empty application diagnostic message, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_scope_mismatch_prefers_unique_snippet_location() {
        let program =
            "(let text (reduce (lambda acc file (cons acc (|> file read! (map lower)))) \"\" ARGV))\n\
(let arrow (lambda xs (unless (empty? xs) (cons \" <- \" xs) \"\")))\n\
(|> (range 0 25)\n\
    (map (lambda i (+# (Int->Char i) 'a'))) ; generate alphabet\n\
    (map (lambda ch { ch (count/char ch text) }))\n\
    (sort (lambda { a na } { b nb } (if (= na nb) (<# a b) (> na nb))))\n\
    (map (lambda { ch n } (cons [ch] \": \" (Integer->String n)\n\
                                (arrow\n\
                                    (cond\n\
                                        (> n 9000) \"It's over Nine Thousaaaaaand!\"\n\
                                        (> n 4000) \"You seem to like this letter\"\n\
                                        (= n 999) \"I have 999 problems and this letter ain't one\"\n\
                                        (or (= n 6) (= 7)) (if (= n 6) \"7\" \"6 7\")\n\
                                        (= n 42) \"Meaning of life\"\n\
                                        (= n 777) \"Lucky\"\n\
                                        (= n 666) \"Devil\"\n\
                                        (= n 1337) \"leet\"\n\
                                        (= n 69) \";)\"\n\
                                        \"\")))))\n\
    (Vector->String '\n'))";

        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_json)
            .expect("diagnostics response should be valid JSON");
        let items = diagnostics
            .as_array()
            .expect("diagnostics response should be an array");
        assert!(
            !items.is_empty(),
            "expected at least one diagnostic, got: {}",
            diagnostics_json
        );

        let wrong_map_pos = (3u64, 10u64);
        let expected_or_pos = (12u64, 10u64);
        let mut hits_or = false;

        for item in items {
            let range = item.get("range").expect("diagnostic should include range");
            let start = range.get("start").expect("range should include start");
            let end = range.get("end").expect("range should include end");
            let sl = start
                .get("line")
                .and_then(|v| v.as_u64())
                .expect("start.line should be u64");
            let sc = start
                .get("character")
                .and_then(|v| v.as_u64())
                .expect("start.character should be u64");
            let el = end
                .get("line")
                .and_then(|v| v.as_u64())
                .expect("end.line should be u64");
            let ec = end
                .get("character")
                .and_then(|v| v.as_u64())
                .expect("end.character should be u64");

            let contains = |line: u64, ch: u64| {
                let after_start = line > sl || (line == sl && ch >= sc);
                let before_end = line < el || (line == el && ch < ec);
                after_start && before_end
            };

            assert!(
                !contains(wrong_map_pos.0, wrong_map_pos.1),
                "diagnostic should not include early map lambda site, got: {}",
                diagnostics_json
            );
            if contains(expected_or_pos.0, expected_or_pos.1) {
                hits_or = true;
            }
        }

        assert!(
            hits_or,
            "expected diagnostic to cover the (or (= n 6) (= 7)) site, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wat_host_print_releases_temporary_string_arg() {
        let expr =
            crate::parser::build(r#"(do (print! "hello") 1)"#).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"print\" (func $v_print_bang"),
            "expected print! to compile through extern import, got wat:\n{}",
            wat
        );
        let host_pos = wat
            .find("call $v_print_bang")
            .expect("expected print! call in wat");
        let release_pos = wat[host_pos..]
            .find("call $rc_release")
            .map(|p| host_pos + p)
            .expect("expected rc_release after host print call");

        assert!(
            release_pos > host_pos,
            "expected temporary [Char] arg to be released after print!, got wat:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_host_print_releases_temporary_serialized_string() {
        let expr =
            crate::parser::build(r#"(print! (serialize 42))"#).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        let serialize_pos = wat
            .find("call $__wasi_serialize_")
            .expect("expected serialize guest-codec call");
        let print_pos = wat[serialize_pos..]
            .find("call $v_print_bang")
            .map(|pos| serialize_pos + pos)
            .expect("expected print host call after serialize");
        let release_pos = wat[print_pos..]
            .find("call $rc_release_vec")
            .map(|pos| print_pos + pos)
            .expect("expected serialized string release after print");

        assert!(
            release_pos > print_pos,
            "expected the temporary result of serialize to be released after print!, got wat:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_user_extern_emits_import_and_direct_call() {
        let expr = crate::parser::build(
            r#"(do (extern env add_one add-one! (Int -> Int)) (add-one! 41))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"env\" \"add_one\" (func $v_add_dash_one_bang_ (param i32) (result i32)))"),
            "expected extern import in wat, got:\n{}",
            wat
        );
        assert!(
            wat.contains("i32.const 41\n    call $v_add_dash_one_bang_"),
            "expected direct extern call in wat main, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_extern_does_not_require_bang_suffix() {
        let expr =
            crate::parser::build(r#"(do (extern env add_one add-one (Int -> Int)) (add-one 41))"#)
                .expect("program should build");
        let inferred = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        );
        assert!(inferred.is_ok(), "got: {:?}", inferred);
    }

    #[test]
    fn test_wasm_lsp_hover_extern_declaration_local_name_shows_signature() {
        let program = r#"(extern env add_one add-one! (Int -> Int))
add-one!"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 0, 20);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("add-one! : Int -> Int"),
            "expected extern declaration hover type info, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_sig_declaration_name_shows_signature() {
        let program = r#"(sig add (Int -> Int -> Int))
(let add (lambda (a b) (+ a b)))"#;
        let hover_json = crate::wasm_api::lsp_hover(program.to_string(), 0, 6);
        let hover: serde_json::Value =
            serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

        let contents = hover
            .get("contents")
            .and_then(|v| v.as_str())
            .expect("hover response should include string contents");

        assert!(
            contents.contains("add : Int -> Int -> Int"),
            "expected sig declaration hover type info, got: {}",
            contents
        );
    }

    #[test]
    fn test_wasm_lsp_hover_sig_preserves_shared_bare_generic_name() {
        let program = r#"(sig add (Int -> T -> Int -> { Int T }))
(let add (lambda (x f y) { (+ x y) f }))
add"#;
        for (line, character) in [(0, 5), (1, 5), (2, 1)] {
            let hover_json = crate::wasm_api::lsp_hover(program.to_string(), line, character);
            let hover: serde_json::Value =
                serde_json::from_str(&hover_json).expect("hover response should be valid JSON");

            let contents = hover
                .get("contents")
                .and_then(|v| v.as_str())
                .expect("hover response should include string contents");

            assert!(
                contents.contains("add : Int -> T -> Int -> {Int T}"),
                "expected sig hover to preserve shared generic variable at {line}:{character}, got: {}",
                contents
            );
        }
    }

    #[test]
    fn test_wasm_lsp_diagnostics_sig_rejects_bare_value_for_vector_generic() {
        let program = r#"(sig add (Int -> T -> Int -> { Int [T] }))
(let add (lambda (x f y) { (+ x y) f }))
add"#;
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let first_message = diagnostics
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item.get("message"))
            .and_then(|message| message.as_str())
            .unwrap_or("");

        assert!(
            first_message.contains("Signature mismatch for 'add'")
                || first_message.contains("Cannot construct infinite type"),
            "expected wasm LSP diagnostic for generic vector mismatch, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_sig_rejects_identity_for_vector_return() {
        let program = r#"(sig fn (T -> [T]))
(let fn (lambda (x) x))
fn"#;
        let diagnostics_json = crate::wasm_api::lsp_diagnostics(program.to_string());
        let diagnostics: serde_json::Value =
            serde_json::from_str(&diagnostics_json).expect("diagnostics should be valid JSON");
        let first_message = diagnostics
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item.get("message"))
            .and_then(|message| message.as_str())
            .unwrap_or("");

        assert!(
            first_message.contains("Signature mismatch for 'fn'")
                || first_message.contains("Cannot construct infinite type"),
            "expected wasm LSP diagnostic for T -> [T] identity mismatch, got: {}",
            diagnostics_json
        );
    }

    #[test]
    fn test_wasm_lsp_diagnostics_sig_rejects_specialized_named_generic() {
        let program = r#"(sig fn (T -> [T]))
(let fn (lambda (x) [3]))"#;
        let diagnostics: serde_json::Value =
            serde_json::from_str(&crate::wasm_api::lsp_diagnostics(program.to_string()))
                .expect("diagnostics should be valid JSON");
        let message = diagnostics
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item["message"].as_str())
            .unwrap_or("");
        assert!(
            message.contains("Signature mismatch for 'fn'")
                && message.contains("generic T was forced to Int"),
            "expected rigid generic diagnostic, got: {diagnostics}"
        );
    }

    #[test]
    fn test_sig_function_signature_matches_inferred_lambda_type() {
        let expr = crate::parser::build(
            r#"(do
                    (sig add (Int -> Int -> Int))
                    (let add (lambda (a b) (+ a b)))
                    (add 1 2))"#,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("matching sig should infer successfully");

        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        assert!(
            !wat.contains("Unsupported free word"),
            "sig should not survive as a runtime dependency, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_sig_contract_predicates_are_checked_as_bool_in_lambda_scope() {
        let invalid = crate::parser::build(
            r#"(do
                  (sig nonnegative (Int -> Int) (requires 42))
                  (let nonnegative (lambda (x) x)))"#,
        )
        .expect("program should parse");
        let error = crate::infer::infer_with_builtins_typed(
            &invalid,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("non-Boolean contract must not infer");
        assert!(
            error.contains("sig contract must be a Bool expression"),
            "{error}"
        );

        let valid = crate::parser::build(
            r#"(do
                  (sig nonnegative (Int -> Int) (requires (>= x 0)))
                  (let nonnegative (lambda (x) x)))"#,
        )
        .expect("program should parse");
        crate::infer::infer_with_builtins_typed(
            &valid,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("parameter-scoped Boolean contract should infer");
    }

    #[test]
    fn test_sig_contracts_retain_standard_library_predicates() {
        let defs = crate::baked::ast_to_definitions(crate::baked::load_ast(), "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program(
            r#"(do
                  (sig singleton
                    (Int -> [Int])
                    (ensures (not (empty? result))))
                  (let singleton (lambda (x) [x]))
                  (let xs (singleton 7))
                  (car xs))"#,
            defs,
        )
        .expect("program should merge with the standard library");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("contract predicates should retain standard-library helpers");
    }

    #[test]
    fn test_baked_native_sig_matches_inferred_lambda_type() {
        let std_ast = crate::baked::load_ast();
        let defs = crate::baked::ast_to_definitions(std_ast, "active library")
            .expect("active library definitions should load");
        let expr = crate::parser::merge_std_and_program(
            r#"(do
                    (sig add (Int -> Int -> Int))
                    (let add (lambda (a b) (+ a b)))
                    (add 1 2))"#,
            defs,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("matching sig should infer successfully");

        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        assert!(
            !wat.contains("sig"),
            "sig should not survive runtime codegen, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_top_level_let_referencing_mut_stays_in_main() {
        let expr = crate::parser::build(
            r#"(do
                    (mut x 10)
                    (let y (+ x 1))
                    (alter! x (+ x y))
                    x)"#,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("program should infer");

        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        assert!(
            !wat.contains("Unsupported free word"),
            "top-level let referencing mut should stay in main, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_runtime_main_lambda_captured_by_nested_callback_is_initialized() {
        // Mutating `zoom` moves the helpers that capture it into main. The
        // nested Vector/new callback must receive the actual `trace` closure,
        // rather than an elided, uninitialized main local.
        let source = r#"(do
            (&mut zoom 0.1)
            (let width 2)
            (let trace (lambda (x y) (*. (Int->Dec x) (&get zoom))))
            (let screen
              (Vector/new
                (lambda (y)
                  (Vector/new (lambda (x) (trace x y)) width))
                width))
            (&alter! zoom (+. (&get zoom) 0.1))
            "ok")"#;
        assert_eq!(
            run_program_output_with_std_and_opts(source, false).trim(),
            "ok"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(source, true).trim(),
            "ok"
        );
    }

    #[test]
    fn test_sig_is_a_reserved_language_form() {
        let _err = crate::parser::build(
            r#"(do
                (letmacro sig (lambda name ignored-type (qq (let (uq name) 42))))
                (sig answer Int)
                answer)"#,
        )
        .expect_err("a user sig macro must be rejected");
    }

    #[test]
    fn test_sig_function_signature_mismatch_errors_naturally() {
        let expr = crate::parser::build(
            r#"(do
                    (sig add (Int -> Int -> Int))
                    (let add (lambda (a b) (and a b)))
                    (add 1 2))"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("mismatched sig should fail");
        assert!(
            err.contains("Signature mismatch for 'add'"),
            "expected signature mismatch header, got: {}",
            err
        );
        assert!(
            err.contains("declared: Int -> Int -> Int"),
            "expected declared type in message, got: {}",
            err
        );
        assert!(
            err.contains("inferred: Bool -> Bool -> Bool"),
            "expected inferred type in message, got: {}",
            err
        );
        assert!(
            err.contains("(let add (lambda a b (and a b)))")
                || err.contains("(let add (lambda (a b) (and a b)))"),
            "expected binding form in message, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_without_matching_binding_errors() {
        let expr = crate::parser::build(r#"(do (sig add (Int -> Int -> Int)) 0)"#)
            .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("unmatched sig should fail");
        assert!(
            err.contains("no matching binding"),
            "expected unmatched sig error, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_non_function_value_mismatch_uses_declared_vs_inferred_message() {
        let expr = crate::parser::build(
            r#"(do
                    (sig xs [Int])
                    (let xs ["a" "b"])
                    xs)"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("mismatched sig should fail");
        assert!(
            err.contains("Signature mismatch for 'xs'"),
            "expected signature mismatch header, got: {}",
            err
        );
        assert!(
            err.contains("declared: [Int]"),
            "expected declared type in message, got: {}",
            err
        );
        assert!(
            err.contains("inferred: [[Char]]"),
            "expected inferred type in message, got: {}",
            err
        );
        assert!(
            err.contains("(let xs (vector (string 97) (string 98)))")
                || err.contains("(let xs [[97] [98]])")
                || err.contains("(let xs [\"a\" \"b\"])"),
            "expected binding form in message, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_non_function_value_match_still_infers() {
        let expr = crate::parser::build(
            r#"(do
                    (sig xs [Int])
                    (let xs [1 2 3])
                    xs)"#,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("matching non-function sig should infer successfully");
    }

    #[test]
    fn test_sig_allows_wildcard_underscore_in_function_signature() {
        let expr = crate::parser::build(
            r#"(do
                    (sig xs (Int -> _ -> Int))
                    (let xs (lambda (x y) 20))
                    (xs 1 true))"#,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("wildcard underscore should allow unconstrained slots");
    }

    #[test]
    fn test_sig_wildcard_underscore_still_enforces_constrained_slots() {
        let expr = crate::parser::build(
            r#"(do
                    (sig xs (Int -> _ -> Bool))
                    (let xs (lambda (x y) 20))
                    (xs 1 true))"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("wildcard underscore should still enforce specified slots");
        assert!(
            err.contains("Signature mismatch for 'xs'"),
            "expected signature mismatch header, got: {}",
            err
        );
        assert!(
            err.contains("declared: Int ->") && err.contains("Bool"),
            "expected declared bool return in message, got: {}",
            err
        );
        assert!(
            err.contains("inferred:") && err.contains("Int"),
            "expected inferred type in message, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_reuses_named_generic_type_variables_within_one_signature() {
        let expr = crate::parser::build(
            r#"(do
                    (sig pair-same (T -> T -> { T T }))
                    (let pair-same (lambda (a b) { a b }))
                    (pair-same 1 true))"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("repeated named generic T should enforce same type");

        assert!(
            err.contains("Argument 2 of pair-same expected Int but got Bool"),
            "expected repeated named generic mismatch, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_reuses_named_generic_inside_vector_type() {
        let ok_expr = crate::parser::build(
            r#"(do
                    (sig head ([T] -> T))
                    (let head (lambda (xs) (car xs)))
                    (head [1 2 3]))"#,
        )
        .expect("program should build");

        crate::infer::infer_with_builtins_typed(
            &ok_expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect("[T] -> T should accept returning the vector element type");

        let bad_expr = crate::parser::build(
            r#"(do
                    (sig bad-head ([T] -> T))
                    (let bad-head (lambda (xs) true))
                    (bad-head [1 2 3]))"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &bad_expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("[T] -> T should reject returning a different type");

        assert!(
            err.contains("Signature mismatch for 'bad-head'")
                && err.contains("generic T was forced to Bool"),
            "expected rigid vector generic mismatch, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_named_generics_are_rigid_and_underscores_remain_flexible() {
        let environment = || crate::types::create_builtin_environment(crate::types::TypeEnv::new());

        for program in [
            r#"(do
                (sig id (T -> T))
                (let id (lambda (x) x))
                {(id 1) (id true)})"#,
            r#"(do
                (sig fn (T -> [T]))
                (let fn (lambda (x) [x]))
                (fn true))"#,
            r#"(do
                (sig keep-left (T -> _ -> T))
                (let keep-left (lambda (x ignored) x))
                (keep-left 1 true))"#,
        ] {
            let expr = crate::parser::build(program).expect("program should parse");
            crate::infer::infer_with_builtins_typed(&expr, environment())
                .expect("implementation should preserve the declared generic roles");
        }

        for (program, binding_name, expected_reason) in [
            (
                r#"(do
                    (sig fn (T -> [T]))
                    (let fn (lambda (x) [3]))
                    fn)"#,
                "fn",
                "generic T was forced to Int",
            ),
            (
                r#"(do
                    (sig fn (T -> [K]))
                    (let fn (lambda (x) [x]))
                    fn)"#,
                "fn",
                "generic T was used where K was declared",
            ),
            (
                r#"(do
                    (sig fn (T -> K -> [{ T K }]))
                    (let fn (lambda (x y) [{ y x }]))
                    fn)"#,
                "fn",
                "generic K was used where T was declared",
            ),
            (
                r#"(do
                    (let make (lambda (captured) (do
                      (sig constant (T -> T))
                      (let constant (lambda (ignored) captured))
                      constant)))
                    (make 1))"#,
                "constant",
                "implementation captures a surrounding monomorphic value",
            ),
        ] {
            let expr = crate::parser::build(program).expect("program should parse");
            let err = crate::infer::infer_with_builtins_typed(&expr, environment())
                .expect_err("implementation must not specialize or reorder generic roles");
            assert!(
                err.contains(&format!("Signature mismatch for '{binding_name}'"))
                    && err.contains(expected_reason),
                "expected rigid generic diagnostic containing {expected_reason:?}, got: {err}"
            );
        }
    }

    #[test]
    fn test_sig_rejects_value_when_named_generic_requires_vector() {
        let expr = crate::parser::build(
            r#"(do
                    (sig add (Int -> T -> Int -> { Int [T] }))
                    (let add (lambda (x f y) { (+ x y) f }))
                    add)"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("declared tuple field [T] should reject returning bare T");

        assert!(
            err.contains("Signature mismatch for 'add'")
                || err.contains("Cannot construct infinite type"),
            "expected [T] mismatch for add, got: {}",
            err
        );
    }

    #[test]
    fn test_sig_rejects_identity_when_return_must_be_vector_of_same_generic() {
        let expr = crate::parser::build(
            r#"(do
                    (sig fn (T -> [T]))
                    (let fn (lambda (x) x))
                    fn)"#,
        )
        .expect("program should build");

        let err = crate::infer::infer_with_builtins_typed(
            &expr,
            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
        )
        .expect_err("T -> [T] should reject identity function");

        assert!(
            err.contains("Signature mismatch for 'fn'")
                || err.contains("Cannot construct infinite type"),
            "expected T -> [T] mismatch for identity, got: {}",
            err
        );
    }

    #[test]
    fn test_pure_program_emits_no_unused_builtin_host_imports() {
        let expr = crate::parser::build("(+ 1 2)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            !wat.contains("(import \"host\""),
            "pure program should not emit unused builtin host imports, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_used_builtin_host_extern_still_emits_import() {
        let expr = crate::parser::build(r#"(print! "hi")"#).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"print\""),
            "used builtin host extern should still emit its import, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_stdin_builtin_host_extern_emits_zero_arg_import() {
        let expr = crate::parser::build("(stdin!)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"read_stdin\" (func $v_stdin_bang_ (result i32)))"),
            "stdin! should emit a zero-arg host import, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_time_builtin_host_extern_emits_zero_arg_import() {
        let expr = crate::parser::build("(time!)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"time\" (func $v_time_bang_ (result i32)))"),
            "time! should emit a zero-arg host import, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_random_builtin_host_extern_emits_zero_arg_import() {
        let expr = crate::parser::build("(random!)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"random\" (func $v_random_bang_ (result i32)))"),
            "random! should emit a zero-arg host import, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wasi_host_replaces_supported_private_host_imports() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        // This fixture deliberately exercises every supported filesystem host
        // operation, so grant the same capabilities the CLI would pass through
        // from `--allow all`.
        let _permissions = ScopedEnvVar::set("QUE_WASI_ALLOW", "all");
        let expr = crate::parser::build(
            r#"(do
                (print! "hi")
                (stdin!)
                (write! "x" (read! "x"))
                (read/chunks! "x" 2 (lambda chunk false))
                (read/lines! "x" (lambda line false))
                (stdin/chunks! 2 (lambda chunk false))
                (list-dir! ".")
                (mkdir! "d")
                (move! "x" "y")
                (delete! "y")
                (sleep! 0)
                (time!)
                (random!)
                (clear!))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        for private_import in [
            "print",
            "read_stdin",
            "read_file",
            "write_file",
            "read_chunks",
            "read_lines",
            "read_stdin_chunks",
            "list_dir",
            "mkdir_p",
            "move",
            "delete",
            "sleep",
            "time",
            "random",
            "clear",
        ] {
            assert!(
                !wat.contains(&format!("(import \"host\" \"{private_import}\"")),
                "WASI mode should replace host.{private_import}, got:\n{wat}"
            );
        }
        for wasi_import in [
            "fd_write",
            "fd_read",
            "path_open",
            "fd_close",
            "fd_readdir",
            "path_create_directory",
            "path_rename",
            "path_unlink_file",
            "poll_oneoff",
            "clock_time_get",
            "random_get",
        ] {
            assert!(
                wat.contains(&format!("\"{wasi_import}\"")),
                "WASI mode should include {wasi_import}, got:\n{wat}"
            );
        }
        assert_eq!(
            wat.matches("\"fd_write\"").count(),
            1,
            "print! and clear! must share one fd_write import"
        );
        wat::parse_str(&wat).expect("combined WASI adapter module should encode");
    }

    #[test]
    fn test_wasi_argv_uses_wasi_arguments_and_initializes_guest_argv() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let expr = crate::parser::build("(get 0 ARGV)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(wat.contains("\"args_sizes_get\""));
        assert!(wat.contains("\"args_get\""));
        assert!(wat.contains("call $__wasi_init_argv"));
        assert!(wat.contains("(func (export \"_start\")"));
        wat::parse_str(&wat).expect("WASI ARGV module should encode");
    }

    #[test]
    fn test_wasi_permissions_reject_missing_capability() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _permissions = ScopedEnvVar::set("QUE_WASI_ALLOW", "print");
        let expr = crate::parser::build(r#"(read! "input.txt")"#).expect("program should build");
        let error = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect_err("read! without read permission should fail");
        assert!(error.contains("read! requires --allow read"), "{error}");
    }

    #[test]
    fn test_wasi_read_reports_missing_file_without_a_raw_trap() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _permissions = ScopedEnvVar::set("QUE_WASI_ALLOW", "read");
        let expr = crate::parser::build(r#"(read! "missing.txt")"#).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(wat.contains("debug.host_error: read!:"), "{wat}");
        assert!(wat.contains("(func $__wasi_read_error"), "{wat}");
        assert!(wat.contains("call $__wasi_proc_exit"), "{wat}");
        assert!(wat.contains("\"fd_write\""), "{wat}");
        wat::parse_str(&wat).expect("WASI read error reporter should encode");
    }

    #[test]
    fn test_wasi_serialize_is_specialized_inside_guest() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let expr =
            crate::parser::build(r#"(serialize {42 -3.25 true 'x' [1 2 3] "hello\nworld"})"#)
                .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(!wat.contains("(import \"host\" \"serialize\""), "{wat}");
        assert!(wat.contains("call $__wasi_serialize_"), "{wat}");
        assert!(wat.contains("func $__serde_string"), "{wat}");
        wat::parse_str(&wat).expect("specialized serializer module should encode");
    }

    #[test]
    fn test_wasi_deserialize_is_specialized_inside_guest() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let expr = crate::parser::build(
            r#"(do
                (sig value {Int {Dec {Bool {Char {[Int] [Char]}}}}})
                (let value (deserialize "{ 42 { -3.25 { true { (char 120) { [1 2 3] \"ok\" } } } } }"))
                (serialize value))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(!wat.contains("(import \"host\" \"deserialize\""), "{wat}");
        assert!(wat.contains("call $__wasi_deserialize_"), "{wat}");
        assert!(wat.contains("func $__deser_string"), "{wat}");
        wat::parse_str(&wat).expect("specialized deserializer module should encode");
    }

    #[test]
    fn test_native_guest_serde_specializes_records_and_payload_enums() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _guest_serde = ScopedEnvVar::set("QUE_GUEST_SERDE", "1");
        let expr = crate::parser::build(
            r#"(do
                (record Point x Int y Int)
                (enum Tree Empty (Node point Point left Tree right Tree))
                (let text (serialize (Node (Point 3 4) Empty Empty)))
                (sig restored Tree)
                (let restored (deserialize text))
                (match restored
                  Empty 0
                  (Node point left right) (+ (Point/x point) (Point/y point))))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("native guest serde program should compile");

        assert!(!wat.contains("(import \"host\" \"serialize\""), "{wat}");
        assert!(!wat.contains("(import \"host\" \"deserialize\""), "{wat}");
        assert!(wat.contains("call $__wasi_serialize_"), "{wat}");
        assert!(wat.contains("call $__wasi_deserialize_"), "{wat}");
        assert!(wat.contains("func $__serde_string"), "{wat}");
        assert!(wat.contains("func $__deser_string"), "{wat}");
        wat::parse_str(&wat).expect("native guest serde module should encode");
    }

    #[test]
    fn test_native_result_renderer_serializes_direct_record_and_payload_enum_return() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _native_result = ScopedEnvVar::set("QUE_NATIVE_RESULT_SERIALIZE", "1");
        let expr = crate::parser::build(
            r#"(do
                (record Point x Int y Int)
                (enum Tree Empty (Node point Point left Tree right Tree))
                (Node (Point 3 4) Empty Empty))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("native result renderer should compile");

        assert!(wat.contains("local $native_result_value i32"), "{wat}");
        assert!(wat.contains("call $__wasi_serialize_"), "{wat}");
        assert!(wat.contains("func $__serde_string"), "{wat}");
        assert!(!wat.contains("(import \"host\" \"serialize\""), "{wat}");
        wat::parse_str(&wat).expect("native result renderer module should encode");
    }

    #[test]
    fn test_native_result_renderer_emits_string_serializer_for_serialize_result() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _native_result = ScopedEnvVar::set("QUE_NATIVE_RESULT_SERIALIZE", "1");
        let expr = crate::parser::build(
            r#"(do
                (enum Tree Empty (Node value Int left Tree right Tree))
                (serialize (Node 4 Empty Empty)))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("native serialized-string result should compile");

        assert!(
            wat.contains("func $__wasi_serialize_5b436861725d"),
            "native result renderer must emit the [Char] serializer:\n{wat}"
        );
        wat::parse_str(&wat).expect("native serialized-string result module should encode");
    }

    #[test]
    fn test_wasi_start_renders_top_level_result() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let expr = crate::parser::build("(+ 1 2)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(wat.contains("(func (export \"_start\")"), "{wat}");
        assert!(wat.contains("call $__serde_int"), "{wat}");
        assert!(wat.contains("call $__wasi_write_text"), "{wat}");
        assert!(wat.contains("\"fd_write\""), "{wat}");
        wat::parse_str(&wat).expect("result-printing WASI module should encode");
    }

    #[test]
    fn test_wasi_no_result_start_drops_result_without_print_runtime() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _no_result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "1");
        let expr = crate::parser::build("(+ 1 2)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(wat.contains("call $__que_main\n    drop"), "{wat}");
        assert!(!wat.contains("\"fd_write\""), "{wat}");
        assert!(!wat.contains("func $__serde_int"), "{wat}");
        wat::parse_str(&wat).expect("silent WASI module should encode");
    }

    #[test]
    fn test_wasi_test_configuration_is_thread_local() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let wasi_barrier = barrier.clone();
        let wasi = std::thread::spawn(move || {
            let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
            wasi_barrier.wait();
            for _ in 0..20 {
                let expr = crate::parser::build("(+ 1 2)").unwrap();
                let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false).unwrap();
                assert!(wat.contains("(func (export \"_start\")"), "{wat}");
            }
        });
        let normal = std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..20 {
                let expr = crate::parser::build("(+ 1 2)").unwrap();
                let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false).unwrap();
                assert!(!wat.contains("(func (export \"_start\")"), "{wat}");
                assert!(wat.contains("(func (export \"main\")"), "{wat}");
            }
        });
        wasi.join().expect("WASI compilation thread should pass");
        normal
            .join()
            .expect("normal compilation thread should pass");
    }

    #[test]
    fn test_stdin_chunks_builtin_host_extern_emits_callback_apply_runtime() {
        let expr = crate::parser::build(r#"(stdin/chunks! 4 (lambda chunk false))"#)
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("(import \"host\" \"read_stdin_chunks\""),
            "stdin/chunks! should emit host import, got:\n{}",
            wat
        );
        assert!(
            wat.contains("(export \"$apply1_i32\""),
            "stdin/chunks! callback support should export apply1, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_optimized_chunked_host_externs_keep_imports() {
        let stdin_expr = crate::parser::build(r#"(stdin/chunks! 4 (lambda chunk false))"#)
            .expect("stdin/chunks! program should build");
        let stdin_wat = crate::wat::compile_program_to_wat_with_opts(&stdin_expr, true)
            .expect("stdin/chunks! program should compile");
        assert!(
            stdin_wat.contains("(import \"host\" \"read_stdin_chunks\""),
            "optimized stdin/chunks! should keep host import, got:\n{}",
            stdin_wat
        );

        let read_expr =
            crate::parser::build(r#"(read/chunks! "input.txt" 4 (lambda chunk false))"#)
                .expect("read/chunks! program should build");
        let read_wat = crate::wat::compile_program_to_wat_with_opts(&read_expr, true)
            .expect("read/chunks! program should compile");
        assert!(
            read_wat.contains("(import \"host\" \"read_chunks\""),
            "optimized read/chunks! should keep host import, got:\n{}",
            read_wat
        );
    }

    #[test]
    fn test_wat_managed_vector_literal_transfers_fresh_nested_ownership() {
        let expr = crate::parser::build("(vector [])").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_new_uninit_i32"),
            "the non-empty managed literal should use exact uninitialized construction, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $vec_push_i32"),
            "exact managed literal construction should not push or grow, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $rc_retain") && !main_wat.contains("call $rc_release"),
            "fresh nested ownership should transfer without RC traffic, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_runtime_exact_managed_vector_literals_preserve_borrowed_and_fresh_values() {
        let source = r#"(let inner [1 2])
(let f (lambda x (+ x 1)))
(let outer [inner inner [3 4]])
(let fs [f f (lambda x (* x 2))])
(+ (get 1 (get 0 outer))
   (get 0 (get 1 outer))
   (get 1 (get 2 outer))
   ((get 0 fs) 4)
   ((get 2 fs) 4))"#;
        assert_eq!(run_program_output_with_std_and_opts(source, false), "20");
        assert_eq!(run_program_output_with_std_and_opts(source, true), "20");
    }

    #[test]
    fn test_wat_scalar_vector_literal_uses_direct_store_construction() {
        let expr = crate::parser::build("(vector 1 2 3)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("i32.const 3") && main_wat.contains("call $vec_new_uninit_i32"),
            "scalar vector literal should allocate exact-size scalar backing storage, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.matches("i32.store").count() >= 3,
            "scalar vector literal should fill exact-size storage through raw stores, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $vec_set_scalar_materialized_i32")
                && !main_wat.contains("call $vec_push_scalar_i32")
                && !main_wat.contains("call $vec_push_i32"),
            "scalar vector literal should avoid set/push helper runtimes, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_scalar_vector_clone_literal_uses_direct_store_construction() {
        let expr = crate::parser::build(
            "(do
               (let clone3 (lambda xs [(+ (get 0 xs) 0) (+ (get 1 xs) 0) (+ (get 2 xs) 0)]))
               (clone3 [4 5 6]))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let clone_start = wat
            .find("(func $v_clone3")
            .or_else(|| wat.find("(func (export \"main\")"))
            .expect("clone3 or main should exist");
        let clone_wat = &wat[clone_start..];

        assert!(
            clone_wat.contains("i32.const 3") && clone_wat.contains("call $vec_new_uninit_i32"),
            "scalar clone literal should allocate exact-size scalar backing storage, got:\n{}",
            clone_wat
        );
        assert!(
            clone_wat.matches("i32.store").count() >= 3,
            "scalar clone literal should fill exact-size storage through raw stores, got:\n{}",
            clone_wat
        );
        assert!(
            !clone_wat.contains("call $vec_set_scalar_materialized_i32")
                && !clone_wat.contains("call $vec_push_scalar_i32")
                && !clone_wat.contains("call $vec_push_i32"),
            "scalar clone literal should avoid set/push helper runtimes, got:\n{}",
            clone_wat
        );
    }

    #[test]
    fn test_wat_proven_contiguous_scalar_clone_uses_bulk_memory_copy() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "(do
               (let clone3 (lambda xs [(get 0 xs) (get 1 xs) (get 2 xs)]))
               (clone3 [4 5 6]))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let clone_wat = named_wat_function(&wat, "v_clone3");

        assert!(
            clone_wat.contains("memory.copy"),
            "a proved contiguous scalar clone should use one bulk copy:\n{clone_wat}"
        );
        assert!(
            clone_wat.contains("i32.load\n    i32.const 3\n    i32.lt_s"),
            "the optimized branch must remain guarded by the source length:\n{clone_wat}"
        );
    }

    #[test]
    fn test_wat_direct_scalar_push_uses_set_append_fast_path() {
        let wat = compile_std_program_to_wat("(do (let xs []) (push! 1 xs) (push! 2 xs) xs)", true);
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $v_push_bang_"),
            "direct push! should be canonicalized before WAT lowering, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("call $vec_set_scalar_materialized_i32"),
            "direct scalar push! should reuse scalar set append fast path, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_runtime_push_canonicalization_preserves_unit_and_managed_values() {
        let result = run_program_output_with_std_and_opts(
            r#"(do
                (let scalar [])
                (let managed [])
                (let unit (push! 1 scalar))
                (push! "hi" managed)
                {unit scalar (get 0 managed)})"#,
            true,
        );
        assert_eq!(result, "{ nil { [1] \"hi\" } }");
    }

    #[test]
    fn test_wat_scalar_get_inlines_without_vec_get_runtime_call() {
        let expr = crate::parser::build("(get 1 [1 2 3])").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $vec_get_i32"),
            "scalar get should inline direct load instead of calling vec_get_i32, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("i32.load"),
            "scalar get inline path should contain direct load, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_ref_get_keeps_vec_get_runtime_call() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
        let expr = crate::parser::build("(get 0 [[]])").expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_get_i32"),
            "ref get should keep vec_get_i32 runtime path, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_tuple_transfers_fresh_managed_fields() {
        let expr = crate::parser::build("(tuple [] [])").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_new_uninit_i32") && !main_wat.contains("call $tuple_new"),
            "tuple construction should allocate exact backing storage directly, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $rc_retain") && !main_wat.contains("call $rc_release"),
            "fresh tuple field ownership should transfer without RC traffic, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_partial_application_releases_fresh_captured_managed_arg() {
        let expr = crate::parser::build("((lambda a b a) [])").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $closure_set_ref"),
            "expected partial application closure capture by ref, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("call $rc_release"),
            "expected fresh captured managed arg to be released after closure capture, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_fst_of_tuple_constructor_avoids_tuple_allocation() {
        let expr = crate::parser::build("(fst (tuple 1 2))").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $tuple_new"),
            "fst of immediate tuple constructor should avoid tuple allocation, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_snd_of_tuple_constructor_avoids_tuple_allocation() {
        let expr = crate::parser::build("(snd (tuple 1 2))").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $tuple_new"),
            "snd of immediate tuple constructor should avoid tuple allocation, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_snd_of_tuple_constructor_avoids_return_temp_spill() {
        let expr = crate::parser::build("(snd (tuple 1 2))").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        let main_flat = main_wat.replace("    ", "");

        assert!(
            main_flat.contains("i32.const 1\ndrop\ni32.const 2"),
            "snd of immediate tuple constructor should leave the second value on the stack, got:\n{}",
            main_wat
        );
        assert!(
            !main_flat.contains("i32.const 2\nlocal.set 1\nlocal.get 1"),
            "snd of immediate tuple constructor should not spill the returned value through a temp, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_tuple_with_one_fresh_side_uses_direct_transfer_lowering() {
        let expr = crate::parser::build("(tuple [] 1)").expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        let main_flat = main_wat.replace("    ", "");

        assert!(
            main_flat.contains("local.set 0\ni32.const 1\nlocal.set 1\ni32.const 2\ncall $vec_new_uninit_i32\nlocal.set 2"),
            "tuple lowering should evaluate both operands before exact construction, got:\n{}",
            main_wat
        );
        assert!(
            !main_flat.contains("call $tuple_new") && !main_flat.contains("call $rc_release_vec"),
            "the fresh-owned side should transfer directly into the tuple, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_runtime_direct_tuple_construction_preserves_borrowed_and_fresh_fields() {
        let source = r#"(let xs [1 2])
(let f (lambda x (+ x 1)))
(let pair {xs [3 4]})
(let fs {f (lambda x (* x 2))})
(+ (get 1 (fst pair))
   (get 0 (snd pair))
   ((fst fs) 4)
   ((snd fs) 4))"#;
        assert_eq!(run_program_output_with_std_and_opts(source, false), "18");
        assert_eq!(run_program_output_with_std_and_opts(source, true), "18");
    }

    #[test]
    fn test_wat_top_level_scalar_vector_get_uses_borrowed_global_cache_path() {
        let expr = crate::parser::build("(do (let xs [1 2 3]) (let f (lambda () (get 1 xs))) (f))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let func_wat = &wat[main_start..];

        assert!(
            func_wat.contains("global.get $g_val_v_xs"),
            "top-level scalar vector get should borrow the cached global value directly, got:\n{}",
            func_wat
        );
        assert!(
            !func_wat.contains("call $rc_retain"),
            "borrowed top-level scalar vector get path should avoid per-access rc_retain, got:\n{}",
            func_wat
        );
    }

    #[test]
    fn test_wat_top_level_managed_vector_is_borrowed_once_per_function() {
        let source = r#"(do
            (let xs ["a" "bb" "ccc"])
            (let total-length (lambda () (do
              (mut i 0)
              (mut total 0)
              (while (< i (length xs)) (do
                (alter! total (+ total (length (get i xs))))
                (alter! i (+ i 1))))
              total)))
            (total-length))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let function_start = wat
            .find("(func $v_total_dash_length")
            .expect("total-length function should exist");
        let function_end = wat[function_start + 1..]
            .find("\n  (func ")
            .map(|offset| function_start + 1 + offset)
            .unwrap_or(wat.len());
        let function_wat = &wat[function_start..function_end];
        let loop_start = function_wat.find("loop").expect("loop should exist");
        let loop_wat = &function_wat[loop_start..];

        assert_eq!(
            function_wat.matches("call $v_xs").count(),
            1,
            "top-level accessor should run at most once on function entry, got:\n{}",
            function_wat
        );
        assert!(
            !loop_wat.contains("call $v_xs")
                && !loop_wat.contains("global.get $g_val_v_xs")
                && !loop_wat.contains("call $rc_release"),
            "hot loop should use the function-scoped borrowed local, got:\n{}",
            function_wat
        );
        assert_eq!(run_program_output(source), "6");
    }

    #[test]
    fn test_wat_non_escaping_destructured_refs_are_borrowed() {
        let source = r#"(do
            (let sum-model (lambda model (do
              (let {left right} model)
              (let {xs ys} left)
              (+ (length xs) (+ (length ys) (length right))))))
            (sum-model {{[1 2] [3]} [4 5 6]}))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let function_start = wat
            .find("(func $v_sum_dash_model")
            .expect("sum-model function should exist");
        let function_end = wat[function_start + 1..]
            .find("\n  (func ")
            .map(|offset| function_start + 1 + offset)
            .unwrap_or(wat.len());
        let function_wat = &wat[function_start..function_end];

        assert!(
            !function_wat
                .lines()
                .any(|line| line.trim().starts_with("call $rc_retain")),
            "non-escaping projections should not be retained, got:\n{}",
            function_wat
        );
        assert!(
            !function_wat
                .lines()
                .any(|line| line.trim().starts_with("call $rc_release")),
            "borrowed projection locals should not be released, got:\n{}",
            function_wat
        );
        assert_eq!(run_program_output(source), "6");
    }

    #[test]
    fn test_wat_concrete_cleanup_slots_use_static_rc_kind() {
        let source = r#"(do
            (let consume-vector (lambda flag (do
              (let xs (if flag [1 2] [3]))
              (length xs))))
            (let consume-closure (lambda n (do
              (let f (lambda x (+ n x)))
              (f 1))))
            (+ (consume-vector true) (consume-closure 4)))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let vector_fn = named_wat_function(&wat, "v_consume_dash_vector");
        let closure_fn = named_wat_function(&wat, "v_consume_dash_closure");

        assert!(
            vector_fn.contains("call $rc_release_vec"),
            "known vector cleanup should call the specialized release, got:\n{}",
            vector_fn
        );
        assert!(
            !vector_fn
                .lines()
                .any(|line| line.trim() == "call $rc_release"),
            "known vector cleanup should not classify the pointer dynamically, got:\n{}",
            vector_fn
        );
        assert!(
            closure_fn
                .lines()
                .any(|line| line.trim() == "call $rc_release"),
            "function values may be static IDs or closure pointers and must remain dynamically classified, got:\n{}",
            closure_fn
        );
        assert_eq!(run_program_output(source), "7");
    }

    #[test]
    fn test_wat_last_use_managed_local_alias_transfers_ownership() {
        let source = r#"(do
            (let move-last (lambda flag (do
              (let xs (if flag [1 2] [3]))
              (let ys xs)
              (length ys))))
            (let keep-source (lambda flag (do
              (let xs (if flag [1 2] [3]))
              (let ys xs)
              (+ (length xs) (length ys)))))
            (+ (move-last true) (keep-source false)))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let moved = named_wat_function(&wat, "v_move_dash_last");
        let retained = named_wat_function(&wat, "v_keep_dash_source");

        assert!(
            !moved.contains("call $rc_retain_vec"),
            "a managed local's final use should transfer ownership to its alias, got:\n{}",
            moved
        );
        assert!(
            retained.contains("call $rc_retain_vec"),
            "a source used after aliasing must retain independent ownership, got:\n{}",
            retained
        );
        assert_eq!(run_program_output(source), "4");
    }

    #[test]
    fn test_wat_direct_parameter_alias_is_borrowed_without_rc_churn() {
        let source = r#"(do
            (let observe (lambda xs (do
              (let alias xs)
              (length alias))))
            (let identity-alias (lambda xs (do
              (let alias xs)
              alias)))
            (let xs [1 2 3])
            (let ys (identity-alias xs))
            (set! 0 9 ys)
            (+ (observe xs) (get 0 xs)))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        wat::parse_str(&wat).expect("debug WAT should validate");
        let observe = named_wat_function(&wat, "v_observe");
        let identity_alias = named_wat_function(&wat, "v_identity_dash_alias");

        for (name, function_wat) in [("observe", observe), ("identity-alias", identity_alias)] {
            assert!(
                !function_wat.contains("call $rc_retain_vec")
                    && !function_wat.contains("call $rc_release_vec"),
                "a direct immutable alias of a managed parameter is borrowed in {name}, got:\n{function_wat}"
            );
        }
    }

    #[test]
    fn test_wat_mutable_parameter_alias_remains_an_rc_owner() {
        let source = r#"(do
            (let replace-local (lambda xs (do
              (mut alias xs)
              (alter! alias [9])
              (+ (length xs) (length alias)))))
            (replace-local [1 2]))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        wat::parse_str(&wat).expect("debug WAT should validate");
        let function_wat = named_wat_function(&wat, "v_replace_dash_local");

        assert!(
            function_wat.contains("call $rc_retain_vec"),
            "a mutable parameter alias may release its old value and must retain ownership, got:\n{function_wat}"
        );
    }

    #[test]
    fn test_wat_last_use_owned_argument_moves_through_direct_alias_wrapper() {
        let moved_source = r#"(do
            (let wrap (lambda xs (do
              (let alias xs)
              alias)))
            (let run (lambda () (do
              (let source [1 2 3])
              (let out (wrap source))
              (length out))))
            (run))"#;
        let retained_source = r#"(do
            (let wrap (lambda xs (do
              (let alias xs)
              alias)))
            (let run (lambda () (do
              (let source [1 2 3])
              (let out (wrap source))
              (+ (length source) (length out)))))
            (run))"#;
        let ambiguous_source = r#"(do
            (let choose (lambda flag left right
              (if flag left right)))
            (let run (lambda () (do
              (let source [1 2 3])
              (let other [4])
              (let out (choose true source other))
              (length out))))
            (run))"#;
        let moved_expr = crate::parser::build(moved_source).expect("program should build");
        let retained_expr = crate::parser::build(retained_source).expect("program should build");
        let ambiguous_expr = crate::parser::build(ambiguous_source).expect("program should build");
        let moved_wat = crate::wat::compile_program_to_wat_with_opts(&moved_expr, false)
            .expect("program should compile");
        let retained_wat = crate::wat::compile_program_to_wat_with_opts(&retained_expr, false)
            .expect("program should compile");
        let ambiguous_wat = crate::wat::compile_program_to_wat_with_opts(&ambiguous_expr, false)
            .expect("program should compile");
        wat::parse_str(&moved_wat).expect("moved WAT should validate");
        wat::parse_str(&retained_wat).expect("retained WAT should validate");
        wat::parse_str(&ambiguous_wat).expect("ambiguous WAT should validate");
        let moved_main = named_wat_function(&moved_wat, "v_run");
        let retained_main = named_wat_function(&retained_wat, "v_run");
        let ambiguous_main = named_wat_function(&ambiguous_wat, "v_run");

        assert!(
            !moved_main.contains("call $rc_retain_vec"),
            "the final owner should move through a direct alias wrapper, got:\n{moved_main}"
        );
        assert!(
            retained_main.contains("call $rc_retain_vec"),
            "a source that remains live needs an independent owner, got:\n{retained_main}"
        );
        assert!(
            ambiguous_main.contains("call $rc_retain_vec"),
            "a wrapper that may return a different argument must retain, got:\n{ambiguous_main}"
        );
    }

    #[test]
    fn test_wat_last_use_managed_alter_transfers_ownership() {
        let moved_source = r#"(do
            (let step (lambda board { [1 2] 1 }))
            (&mut state [9])
            (mut acc 0)
            (mut i 0)
            (while (< i 100) (do
              (let {next value} (step (&get state)))
              (&alter! state next)
              (alter! acc (+ acc value))
              (alter! i (+ i 1))))
            acc)"#;
        let retained_source = r#"(do
            (let step (lambda board { [1 2] 1 }))
            (&mut state [9])
            (mut acc 0)
            (mut i 0)
            (while (< i 100) (do
              (let {next value} (step (&get state)))
              (&alter! state next)
              (alter! acc (+ acc (length next)))
              (alter! i (+ i 1))))
            acc)"#;
        let moved_wat = compile_std_program_to_wat(moved_source, true);
        let retained_wat = compile_std_program_to_wat(retained_source, true);
        let moved_main = moved_wat
            .split("(func (export \"main\")")
            .nth(1)
            .expect("main export should exist");
        let retained_main = retained_wat
            .split("(func (export \"main\")")
            .nth(1)
            .expect("main export should exist");

        assert!(
            !moved_main.contains("call $rc_retain_vec"),
            "a managed local's final use should transfer ownership into a mutable local, got:\n{}",
            moved_main
        );
        assert!(
            retained_main.contains("call $rc_retain_vec"),
            "replacement must retain a source that remains live, got:\n{}",
            retained_main
        );
        assert_eq!(
            run_program_output_with_std_and_opts(moved_source, true),
            "100"
        );
        assert_eq!(
            run_program_output_with_std_and_opts(retained_source, true),
            "200"
        );
    }

    #[test]
    fn test_borrowed_destructured_vector_mutation_updates_owner() {
        let source = r#"(do
            (let update! (lambda model (do
              (let {xs ignored} model)
              (set! 0 9 xs)
              nil)))
            (let model {[1 2] [3]})
            (update! model)
            (get 0 (fst model)))"#;
        assert_eq!(run_program_output(source), "9");
    }

    #[test]
    fn test_returned_destructured_ref_keeps_owned_lifetime() {
        let source = r#"(do
            (let first-part (lambda model (do
              (let {left ignored} model)
              left)))
            (first-part {[1 2] [3]}))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let function_start = wat
            .find("(func $v_first_dash_part")
            .expect("first-part function should exist");
        let function_end = wat[function_start + 1..]
            .find("\n  (func ")
            .map(|offset| function_start + 1 + offset)
            .unwrap_or(wat.len());
        let function_wat = &wat[function_start..function_end];

        assert!(
            function_wat
                .lines()
                .any(|line| line.trim().starts_with("call $rc_retain")),
            "escaping projection should retain ownership, got:\n{}",
            function_wat
        );
        assert_eq!(run_program_output(source), "[1 2]");
    }

    #[test]
    fn test_wat_top_level_scalar_vector_set_avoids_per_access_retain() {
        let expr = crate::parser::build(
            "(do (let xs [1 2 3]) (let f! (lambda () (do (set! 1 9 xs) (get 1 xs)))) (f!))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let func_wat = &wat[main_start..];

        assert!(
            !func_wat.contains("call $rc_retain"),
            "top-level scalar vector set path should avoid per-access rc_retain, got:\n{}",
            func_wat
        );
    }

    #[test]
    fn test_wat_top_level_helper_built_scalar_vector_set_uses_materialized_fast_path() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build(
            r#"(do
                (let make-ints (lambda n (do
                  (let xs [])
                  (mut i 0)
                  (while (< i n) (do
                    (set! (length xs) 0 xs)
                    (alter! i (+ i 1))))
                  xs)))
                (let xs (make-ints 3))
                (set! 1 9 xs)
                (get 1 xs))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_set_scalar_materialized_i32"),
            "top-level helper-built scalar vector set should use materialized fast path, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_top_level_let_mutated_by_main_stays_local_to_main() {
        let expr = crate::parser::build(
            r#"(do
                (let xs [1 2 3])
                (set! 1 9 xs)
                (get 1 xs))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let before_main = &wat[..main_start];
        let main_wat = &wat[main_start..];

        assert!(
            !before_main.contains("(func $v_xs "),
            "main-mutated top-level let should not be compiled as cached global def, got:\n{}",
            before_main
        );
        assert!(
            !main_wat.contains("global.get $g_val_v_xs"),
            "main-mutated top-level let should be a local main value, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_top_level_value_after_callback_capture_is_not_eagerly_cached() {
        let source = r#"(let xs [])
((lambda () (push! 1 xs)))
(let n (length xs))
n"#;
        assert_eq!(run_program_output_with_std_and_opts(source, false), "1");
        assert_eq!(run_program_output_with_std_and_opts(source, true), "1");

        let wat = compile_std_program_to_wat(source, true);
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        assert!(
            !wat[..main_start].contains("(func $v_n "),
            "a value depending on callback-mutated state must stay sequenced in main:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_append_fill_loop_uses_filled_scalar_vector_constructor() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            r#"(do
                (let xs [])
                (mut i 0)
                (while (<= i 10) (do
                  (set! (length xs) 1 xs)
                  (alter! i (+ i 1))))
                (set! 3 0 xs)
                (get 3 xs))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_new_filled_i32"),
            "append-fill loop should become a filled scalar vector constructor, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $vec_set_scalar_materialized_i32"),
            "constant replacement after append-fill should use proven length, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_runtime_bulk_initialized_scalar_vectors_keep_all_values() {
        let source = r#"
(let filled [])
(mut i 0)
(while (< i 130)
  (do
    (set! (length filled) 7 filled)
    (alter! i (+ i 1))))
(let zeroed [])
(mut j 0)
(while (< j 130)
  (do
    (set! (length zeroed) 0 zeroed)
    (alter! j (+ j 1))))
{(+ (get 0 filled) (get 1 filled) (get 64 filled) (get 129 filled))
 (+ (get 0 zeroed) (get 1 zeroed) (get 64 zeroed) (get 129 zeroed))}
"#;
        assert_eq!(run_program_output(source), "{ 28 0 }");
    }

    #[test]
    fn test_wat_scalar_while_alter_discard_does_not_emit_unit_drops_in_hot_loop() {
        let expr = crate::parser::build(
            r#"(do
                (let MOD 100000007)
                (let N 1000000)
                (mut i 1)
                (mut acc 0)
                (while (<= i N) (do
                  (alter! acc (% (+ acc i) MOD))
                  (alter! i (+ i 1))))
                acc)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("drop"),
            "scalar while/alter loop should not materialize discarded Unit values, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_discarded_if_does_not_emit_result_value() {
        let expr = crate::parser::build(
            r#"(do
                    (mut x 0)
                    (if true
                        (alter! x 1)
                        nil)
                    x)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("(if (result i32)"),
            "discarded if should compile as statement control flow, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("i32.const 0\n    )\n  )\n    drop"),
            "discarded if should not materialize Unit only to drop it, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_discarded_and_or_do_not_emit_result_value() {
        let expr = crate::parser::build(
            r#"(do
                    (mut x 0)
                    (and true (do (alter! x 1) true))
                    (or false (do (alter! x (+ x 2)) false))
                    x)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("(if (result i32)"),
            "discarded and/or should compile as statement control flow, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_proven_while_loop_hoists_length_and_uses_unchecked_scalar_get() {
        let expr = crate::parser::build(
            r#"(do
                    (let xs [1 2 3 4])
                    (mut i 0)
                    (mut acc 0)
                    (while (< i (length xs))
                      (do
                        (alter! acc (+ acc (get i xs)))
                        (alter! i (+ i 1))))
                    acc)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $vec_get_i32"),
            "proven loop scalar get should inline unchecked load, got:\n{}",
            main_wat
        );
        assert_eq!(
            main_wat.matches("i32.load\n    i32.lt_s").count(),
            1,
            "proven loop should read the vector header once for its exit condition, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_small_scalar_helper_inlines_into_later_lambda_body() {
        let expr = crate::parser::build(
            r#"(do
                    (let idx (lambda size x y (+ x (* y size))))
                    (let read-at (lambda board size x y (get (idx size x y) board)))
                    (read-at [1 2 3 4] 2 1 1))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");

        assert!(
            !wat.contains("call $v_idx"),
            "small scalar helper should inline into later lambda body, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_branchy_scalar_helper_inlines_into_later_lambda_body() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _inline_cost = ScopedEnvVar::set("QUE_SMALL_SCALAR_INLINE_COST", "64");
        let expr = crate::parser::build(
            r#"(do
                    (let Counter->Char
                      (lambda counter
                        (if (= counter 1)
                            (char 49)
                            (if (= counter 2)
                                (char 50)
                                (if (= counter 3)
                                    (char 51)
                                    (char (+ 48 counter)))))))
                    (let encode
                      (lambda xs
                        (do
                          (let out [])
                          (mut counter 1)
                          (push! (Counter->Char counter) out)
                          out)))
                    (encode [1]))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let encode_start = wat
            .find("(func $v_encode")
            .expect("encode helper should exist");
        let encode_rest = &wat[encode_start..];
        let encode_end = encode_rest
            .find("\n  (func ")
            .and_then(|idx| if idx == 0 { None } else { Some(idx) })
            .unwrap_or(encode_rest.len());
        let encode_wat = &encode_rest[..encode_end];

        assert!(
            !encode_wat.contains("call $v_Counter_dash__gt_Char"),
            "branchy scalar helper should inline into encode, got:\n{}",
            encode_wat
        );
        assert!(
            encode_wat.contains("i32.const 49"),
            "inlined helper branch should remain in encode, got:\n{}",
            encode_wat
        );
    }

    #[test]
    fn test_wat_split_wat_separates_runtime_and_user_modules() {
        let expr = crate::parser::build("[1 2 3]").expect("program should build");
        let split = crate::wat::compile_program_to_split_wat(&expr)
            .expect("split wat compilation should succeed");

        assert!(
            split.runtime_wat.contains("(func $alloc"),
            "runtime module should contain allocator helpers, got:\n{}",
            split.runtime_wat
        );
        assert!(
            !split.user_wat.contains("(func $alloc"),
            "user module should not duplicate allocator helpers, got:\n{}",
            split.user_wat
        );
        assert!(
            split
                .user_wat
                .contains("(import \"que_runtime\" \"memory\""),
            "user module should import runtime memory, got:\n{}",
            split.user_wat
        );
        assert!(
            split.user_wat.contains("(func (export \"main\")"),
            "user module should contain main export, got:\n{}",
            split.user_wat
        );
    }

    #[test]
    fn test_wat_loop_get_keeps_checked_path_without_nonnegative_index_proof() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build(
            r#"(do
                    (let xs [1 2 3 4])
                    (mut i -1)
                    (mut acc 0)
                    (while (< i (length xs))
                      (do
                        (alter! acc (+ acc (get i xs)))
                        (alter! i (+ i 1))))
                    acc)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("unreachable"),
            "loop with possibly negative index should keep bounds traps, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_runtime_proven_while_loop_scalar_get_stays_correct() {
        let result = run_program_output(
            r#"(do
                (let xs [1 2 3 4])
                (mut i 0)
                (mut acc 0)
                (while (< i (length xs))
                  (do
                    (alter! acc (+ acc (get i xs)))
                    (alter! i (+ i 1))))
                acc)"#,
        );
        assert_eq!(result, "10");
    }

    #[test]
    fn test_runtime_discarded_and_or_preserve_short_circuit_effects() {
        let result = run_program_output(
            r#"(do
                (mut x 0)
                (and false (do (alter! x 1) true))
                (or true (do (alter! x 2) false))
                (and true (do (alter! x (+ x 3)) true))
                (or false (do (alter! x (+ x 4)) false))
                x)"#,
        );
        assert_eq!(result, "7");
    }

    #[test]
    fn test_wat_top_level_tuple_return_call_destructure_avoids_tuple_allocation() {
        let expr = crate::parser::build(
            r#"(do
                    (let pair-score (lambda x (do
                      (let y (+ x 1))
                      { y (+ y 1) })))
                    (let use-score (lambda x (do
                      (let result (pair-score x))
                      (let a (fst result))
                      (let b (snd result))
                      (+ a b))))
                    (use-score 10))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let use_score_start = wat
            .find("(func $v_use_dash_score")
            .or_else(|| wat.find("(func (export \"main\")"))
            .expect("use-score or main should exist");
        let use_score_wat = &wat[use_score_start..];

        assert!(
            !use_score_wat.contains("call $tuple_new"),
            "top-level tuple-return call destructure should avoid tuple allocation, got:\n{}",
            use_score_wat
        );
        assert!(
            !use_score_wat.contains("call $tuple_fst")
                && !use_score_wat.contains("call $tuple_snd"),
            "top-level tuple-return call destructure should avoid tuple projections, got:\n{}",
            use_score_wat
        );
    }

    #[test]
    fn test_wat_delayed_tuple_return_call_destructure_avoids_tuple_allocation() {
        let expr = crate::parser::build(
            r#"(do
                    (let pair-score (lambda x (do
                      (let y (+ x 1))
                      { y (+ y 1) })))
                    (let use-score (lambda x (do
                      (let result (pair-score x))
                      (let unrelated (* x 3))
                      (let alias result)
                      (let a (fst alias))
                      (let b (snd alias))
                      (+ unrelated a b))))
                    (use-score 10))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let use_score_start = wat
            .find("(func $v_use_dash_score")
            .or_else(|| wat.find("(func (export \"main\")"))
            .expect("use-score or main should exist");
        let use_score_wat = &wat[use_score_start..];

        assert!(
            !use_score_wat.contains("call $tuple_new"),
            "delayed tuple-return call destructure should avoid tuple allocation, got:\n{}",
            use_score_wat
        );
        assert!(
            !use_score_wat.contains("call $tuple_fst")
                && !use_score_wat.contains("call $tuple_snd"),
            "delayed tuple-return call destructure should avoid tuple projections, got:\n{}",
            use_score_wat
        );
    }

    #[test]
    fn test_wat_nested_tuple_helper_chain_destructure_inlines_helper_calls() {
        let expr = crate::parser::build(
            r#"(do
                    (let padd (lambda x y (do
                      (let {a b} x)
                      (let {c d} y)
                      { (+ a c) (+ b d) })))
                    (let p2 (lambda x (padd x x)))
                    (let p4 (lambda x (p2 (p2 x))))
                    (let use-score (lambda x (do
                      (let result (p4 {x (+ x 1)}))
                      (let unrelated (* x 3))
                      (let {a b} result)
                      (+ unrelated a b))))
                    (use-score 10))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let use_score_start = wat
            .find("(func $v_use_dash_score")
            .expect("use-score should exist");
        let use_score_wat = &wat[use_score_start..];

        assert!(
            !use_score_wat.contains("call $v_p4") && !use_score_wat.contains("call $v_padd"),
            "nested tuple-helper chain destructure should inline helper calls, got:\n{}",
            use_score_wat
        );
    }

    #[test]
    fn test_wat_branch_tuple_return_call_destructure_avoids_tuple_allocation() {
        let expr = crate::parser::build(
            r#"(do
                    (let choose (lambda flag x
                      (if flag
                          { x (+ x 1) }
                          { (+ x 2) (+ x 3) })))
                    (let use-choice (lambda flag (do
                      (let result (choose flag 10))
                      (let a (fst result))
                      (let b (snd result))
                      (+ a b))))
                    (use-choice true))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let use_choice_start = wat
            .find("(func $v_use_dash_choice")
            .or_else(|| wat.find("(func (export \"main\")"))
            .expect("use-choice or main should exist");
        let use_choice_wat = &wat[use_choice_start..];

        assert!(
            !use_choice_wat.contains("call $tuple_new"),
            "branch tuple-return call destructure should avoid tuple allocation, got:\n{}",
            use_choice_wat
        );
        assert!(
            !use_choice_wat.contains("call $tuple_fst")
                && !use_choice_wat.contains("call $tuple_snd"),
            "branch tuple-return call destructure should avoid tuple projections, got:\n{}",
            use_choice_wat
        );
    }

    #[test]
    fn test_wat_tail_call_lowers_do_wrapped_self_recursion_to_loop() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let _self_tco = ScopedEnvVar::set("QUE_SELF_TCO", "loop");
        let expr = crate::parser::build(
            r#"(do
                    (letrec rev (lambda ([head . tail] ys)
                      (let next (cons [head] ys))
                      (if (= (length tail) 0)
                          next
                          (rev tail next))))
                    (length (rev [1 2 3 4 5 6 7 8 9 10] [])))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let rev_start = wat.find("(func $v_rev").expect("rev should exist");
        let rev_wat = &wat[rev_start..];

        assert!(
            rev_wat.contains("(loop $que_tail_recur") && rev_wat.contains("br $que_tail_recur"),
            "do-wrapped direct self recursion should compile to a local loop, got:\n{}",
            rev_wat
        );
        assert!(
            !rev_wat.contains("return_call $v_rev"),
            "direct self recursion should not need return_call once lowered to a loop, got:\n{}",
            rev_wat
        );
    }

    #[test]
    fn test_wat_self_tail_return_call_mode_remains_available_for_comparison() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let _self_tco = ScopedEnvVar::set("QUE_SELF_TCO", "return-call");
        let expr = crate::parser::build(
            r#"(do
                    (letrec countdown (lambda n
                      (if (= n 0) 0 (countdown (- n 1)))))
                    (countdown 10))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let countdown_start = wat
            .find("(func $v_countdown")
            .expect("countdown should exist");
        let countdown_wat = &wat[countdown_start..];
        assert!(countdown_wat.contains("return_call $v_countdown"));
        assert!(!countdown_wat.contains("(loop $que_tail_recur"));
    }

    #[test]
    fn test_runtime_tail_loop_preserves_managed_arguments_and_locals() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let _self_tco = ScopedEnvVar::set("QUE_SELF_TCO", "loop");
        let output = run_program_output_unlocked(
            r#"(do
                (letrec rev (lambda ([head . tail] ys)
                  (let next (cons [head] ys))
                  (if (= (length tail) 0)
                      next
                      (rev tail next))))
                (rev [1 2 3 4 5 6 7 8 9 10] []))"#,
        );
        assert_eq!(output, "[10 9 8 7 6 5 4 3 2 1]");
    }

    #[test]
    fn test_tail_recursive_mutating_call_preserves_all_managed_arguments() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _tco = ScopedEnvVar::set("QUE_TCO", "conservative");
        let output = run_program_output_unlocked(
            r#"(do
                (letrec expand-token!
                  (lambda (token merge-left merge-right out)
                    (if (< token 256)
                        (set! (length out) token out)
                        (do
                          (let i (- token 256))
                          (expand-token! (get i merge-left) merge-left merge-right out)
                          (expand-token! (get i merge-right) merge-left merge-right out)))))
                (let out [0])
                (expand-token! 256 [65] [66] out)
                out)"#,
        );
        assert_eq!(output, "[0 65 66]");
    }

    #[test]
    fn test_runtime_opt_builtin_function_alias_call_works() {
        let _guard = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prev_tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let result = run_program_output_unlocked(
            r#"(do
                (let base (lambda a b [a (+ a 1) b]))
                (let alias1 base)
                (let f alias1)
                (f 1 10))"#,
        );
        drop(prev_tco);
        assert_eq!(result, "[1 2 10]");
    }

    #[test]
    fn test_runtime_builtin_car_alias_can_be_passed_to_map() {
        let output = run_program_output_with_std_and_opts(
            r#"(do
                (let head car)
                (map head [[1] [2] [3]]))"#,
            true,
        );
        assert_eq!(output, "[1 2 3]");
    }

    #[test]
    fn test_checked_bounds_are_not_elided_after_clear_through_an_alias() {
        let error = run_program_error_with_debug_guards(
            r#"(do
                (let xs [1])
                (let clear empty!)
                (clear xs)
                (get 0 xs))"#,
        );
        assert!(
            !error.is_empty(),
            "clearing through an alias must retain the later get bounds check"
        );
    }

    #[test]
    fn test_top_level_builtin_mutator_alias_preserves_let_snapshot_order() {
        let length = run_program_output(
            r#"(do
                (let xs [1])
                (let clear empty!)
                (let saved (length xs))
                (clear xs)
                [saved (length xs)])"#,
        );
        assert_eq!(length, "[1 0]");

        let boolean = run_program_output_with_std_and_opts(
            r#"(do
                (let xs [1])
                (let clear empty!)
                (let saved (not (empty? xs)))
                (clear xs)
                [saved saved (empty? xs)])"#,
            true,
        );
        assert_eq!(boolean, "[true true true]");
    }

    #[test]
    fn test_runtime_impure_branch_tuple_return_destructure_preserves_effects() {
        let result = run_program_output(
            r#"(do
                (let choose! (lambda flag xs
                  (if flag
                      { 1 2 }
                      (do
                        (set! 0 9 xs)
                        { 3 (get 0 xs) }))))
                (let use-choice! (lambda flag (do
                  (let xs [0])
                  (let result (choose! flag xs))
                  (let a (fst result))
                  (let b (snd result))
                  (+ a b (get 0 xs)))))
                (+ (use-choice! true) (use-choice! false)))"#,
        );
        assert_eq!(result, "24");
    }

    #[test]
    fn test_wat_tuple_temp_used_only_for_projections_releases_early() {
        let expr = crate::parser::build(
            r#"((lambda
                  (do
                    (let mk (lambda x y { x y }))
                    (let t (mk [1] [2]))
                    (let a (fst t))
                    (let b (snd t))
                    (+ (length a) (length b)))))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let wat_flat = wat.replace("    ", "");

        assert!(
            wat_flat.contains("local.get 1\ncall $rc_release_vec\ndrop\ni32.const 0\nlocal.set 1"),
            "tuple temp used only for projections should be released early, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_unused_pure_let_inside_lambda_body_is_not_emitted() {
        let expr = crate::parser::build(
            r#"(do
                    (let fn (lambda ()
                      (let x (+ 1 2 3 5))
                      (let y (* 56 2))
                      (* x (/ 132 2))))
                    (fn))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");

        assert!(
            !wat.contains("i32.const 112"),
            "unused pure local binding should not be emitted, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_tuple_temp_kept_when_used_after_projection() {
        let expr = crate::parser::build(
            r#"((lambda
                  (do
                    (let mk (lambda x y { x y }))
                    (let t (mk [1] [2]))
                    (let a (fst t))
                    (+ (length a) (length (snd t))))))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let wat_flat = wat.replace("    ", "");

        assert!(
            !wat_flat.contains(
                "call $tuple_snd\nlocal.get 1\ncall $rc_release\ndrop\ni32.const 0\nlocal.set 1"
            ),
            "tuple temp still used later should not be released early, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_statically_typed_tuple_projections_inline_direct_loads() {
        let source = r#"(do
          (let sum-pair (lambda pair (+ (fst pair) (snd pair))))
          (sum-pair {20 22}))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let function_start = wat
            .find("(func $v_sum_dash_pair")
            .expect("sum-pair function should exist");
        let function_end = wat[function_start + 1..]
            .find("\n  (func ")
            .map(|offset| function_start + 1 + offset)
            .unwrap_or(wat.len());
        let function_wat = &wat[function_start..function_end];

        assert!(
            !function_wat.contains("call $tuple_fst") && !function_wat.contains("call $tuple_snd"),
            "typed tuple projections should avoid runtime helpers, got:\n{}",
            function_wat
        );
        assert!(
            function_wat.matches("i32.const 16").count() >= 2,
            "typed projections should load through the tuple data pointer, got:\n{}",
            function_wat
        );
        assert_eq!(run_program_output(source), "42");
    }

    #[test]
    fn test_wat_initial_managed_local_bind_does_not_release_zero_slot() {
        let expr = crate::parser::build(
            r#"((lambda
                  (do
                    (let xs [1])
                    (length xs))))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let wat_flat = wat.replace("    ", "");

        assert!(
            !wat_flat.contains("local.get 0\ncall $rc_release\ndrop\nlocal.set 0")
                && !wat_flat.contains("local.get 0\ncall $rc_release_vec\ndrop\nlocal.set 0"),
            "initial managed local binding should not release a zero-initialized slot, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_last_use_release_for_managed_do_local() {
        let expr = crate::parser::build(
            r#"((lambda
                  (do
                    (let xs [1])
                    (length xs)
                    0)))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let wat_flat = wat.replace("    ", "");

        assert!(
            wat_flat.contains(
                "local.get 0\ni32.load\ndrop\nlocal.get 0\ncall $rc_release_vec\ndrop\ni32.const 0\nlocal.set 0"
            ),
            "managed do-local should be released after its last non-final use, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_scalar_set_on_materialized_local_uses_materialized_scalar_set_runtime() {
        let expr = crate::parser::build("((lambda (do (let xs [1]) (set! 0 2 xs) xs)))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("i32.store"),
            "constant-index scalar replacement should emit a direct store fast branch, got:\n{}",
            wat
        );
        assert!(
            wat.contains("if (result i32)"),
            "constant-index scalar replacement should guard direct store and keep fallback semantics, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_dynamic_scalar_set_emits_direct_store_fast_branch() {
        let expr = crate::parser::build("(do (let xs [1 2 3]) (mut i 1) (set! i 9 xs) xs)")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("i32.store"),
            "dynamic-index scalar replacement should emit a direct store fast branch, got:\n{}",
            main_wat
        );
        assert!(
            main_wat.contains("call $vec_set_scalar_materialized_i32"),
            "dynamic-index scalar set! should keep runtime fallback for append/out-of-range semantics, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $vec_set_scalar_i32"),
            "dynamic-index scalar set! should avoid the generic scalar set runtime in main, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_counted_replacement_loop_hoists_scalar_data_pointer_for_set() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "((lambda (do
                (let xs [1 2 3])
                (mut i 0)
                (while (< i (length xs))
                  (do
                    (set! i (+ (get i xs) 1) xs)
                    (alter! i (+ i 1))))
                xs)))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_end = wat[main_start + 1..]
            .find("\n  (func ")
            .map(|offset| main_start + 1 + offset)
            .unwrap_or(wat.len());
        let main_wat = &wat[main_start..main_end];
        let loop_start = main_wat
            .find("loop\n    local.get 1")
            .expect("counted loop should exist");
        let loop_wat = &main_wat[loop_start..];

        assert!(
            main_wat.contains("call $vec_len\n    local.set"),
            "counted loop should cache vector length, got:\n{}",
            main_wat
        );
        assert!(
            loop_wat.contains("i32.store"),
            "counted replacement set! should lower to a raw store, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_materialize_i32"),
            "stable counted replacement loop should not materialize inside the loop, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_set_scalar_materialized_i32"),
            "stable counted replacement loop should not call scalar set helper inside the loop, got:\n{}",
            loop_wat
        );
    }

    #[test]
    fn test_wat_read_only_managed_vector_loop_hoists_data_pointer_for_get() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let source = r#"((lambda (do
                (let xs ["a" "bb" "ccc"])
                (mut i 0)
                (mut total 0)
                (while (< i (length xs))
                  (do
                    (alter! total (+ total (length (get i xs))))
                    (alter! i (+ i 1))))
                total)))"#;
        let expr = crate::parser::build(source).expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_end = wat[main_start + 1..]
            .find("\n  (func ")
            .map(|offset| main_start + 1 + offset)
            .unwrap_or(wat.len());
        let main_wat = &wat[main_start..main_end];
        let loop_start = main_wat.find("loop").expect("counted loop should exist");
        let loop_wat = &main_wat[loop_start..];

        assert!(
            !loop_wat.contains("call $vec_get_i32"),
            "read-only managed-vector get should be a direct load, got:\n{}",
            main_wat
        );
        assert!(
            loop_wat.contains("i32.load"),
            "managed-vector loop should directly load the element, got:\n{}",
            main_wat
        );
        assert!(
            main_wat[..loop_start]
                .contains("i32.const 16\n    i32.add\n    i32.load\n    local.set"),
            "managed-vector data pointer should be cached before the loop, got:\n{}",
            main_wat
        );
        assert_eq!(run_program_output_unlocked(source), "6");
    }

    #[test]
    fn test_runtime_loop_local_managed_vector_get_does_not_use_preloop_data_pointer() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let source = r#"
(let f (lambda _ (do
  (let post [])
  (push! [1 97] post)
  (mut t 0)
  (mut result -1)
  (while (< t (length post))
    (let token (get t post))
    (alter! result (get 0 token))
    (alter! t (+ t 1)))
  result)))
(f 0)
"#;

        let without_optimizer = run_program_output_with_std_and_opts_unlocked(source, false);
        let with_optimizer = run_program_output_with_std_and_opts_unlocked(source, true);
        assert_eq!(without_optimizer, "1");
        assert_eq!(with_optimizer, without_optimizer);
    }

    #[test]
    fn test_wat_managed_vector_loop_with_alias_mutation_reloads_data_pointer() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            r#"((lambda (do
                (let xs ["a" "bb"])
                (let alias xs)
                (mut i 0)
                (while (< i (length xs))
                  (do
                    (length (get i xs))
                    (set! i "changed" alias)
                    (alter! i (+ i 1))))
                xs)))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        let loop_start = main_wat.find("loop").expect("counted loop should exist");
        let loop_wat = &main_wat[loop_start..];

        assert!(
            !loop_wat.contains("call $vec_get_i32")
                && loop_wat.contains("i32.const 16")
                && loop_wat.contains("i32.load"),
            "an unchecked managed get may inline, but a possible alias mutation must reload the current data pointer inside the loop, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_cached_length_replacement_loop_hoists_scalar_data_pointer() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "((lambda (do
                (let xs [1 2 3])
                (let n (length xs))
                (mut i 0)
                (while (< i n)
                  (do
                    (set! i (+ (get i xs) 1) xs)
                    (alter! i (+ i 1))))
                xs)))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        let loop_start = main_wat
            .find("loop")
            .expect("cached-length loop should exist");
        let loop_wat = &main_wat[loop_start..];

        assert!(loop_wat.contains("i32.load"), "{main_wat}");
        assert!(loop_wat.contains("i32.store"), "{main_wat}");
        assert!(
            !loop_wat.contains("call $vec_materialize_i32"),
            "{main_wat}"
        );
        assert!(
            !loop_wat.contains("call $vec_set_scalar_materialized_i32"),
            "{main_wat}"
        );
    }

    #[test]
    fn test_cached_length_loop_with_resize_keeps_snapshot_semantics() {
        let result = run_program_output(
            r#"(do
                (let xs [1])
                (let n (length xs))
                (mut i 0)
                (while (< i n) (do
                  (set! i 2 xs)
                  (set! (length xs) 9 xs)
                  (alter! i (+ i 1))))
                xs)"#,
        );
        assert_eq!(result, "[2 9]");
    }

    #[test]
    fn test_nested_loop_growth_rechecks_dynamic_length_bound() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let source = r#"(do
            (let q [0])
            (mut head 0)
            (while (< head (length q))
              (let v (get head q))
              (loop k (< k 2)
                (when (= v 0)
                  (push! (+ k 1) q)))
              (++ head))
            [head (length q)])"#;

        // The nested loop grows q from [0] to [0 1 2].  The outer condition
        // is dynamic, so it must read q's current length on every iteration.
        let debug = run_program_output_with_std_and_opts_unlocked(source, false);
        let optimized = run_program_output_with_std_and_opts_unlocked(source, true);
        assert_eq!(debug, "[3 3]");
        assert_eq!(optimized, debug);
    }

    #[test]
    fn test_captured_vector_growth_rechecks_dynamic_length_bound() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let source = r#"(do
            (let q [0])
            (mut head 0)
            (while (< head (length q))
              (let grow!
                (lambda ()
                  (when (= (length q) 1)
                    (push! 1 q))))
              (grow!)
              (++ head))
            [head (length q)])"#;

        let debug = run_program_output_with_std_and_opts_unlocked(source, false);
        let optimized = run_program_output_with_std_and_opts_unlocked(source, true);
        assert_eq!(debug, "[2 2]");
        assert_eq!(optimized, debug);
    }

    #[test]
    fn test_wat_constant_bound_replacement_loop_hoists_scalar_data_pointer_for_set() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "(let bump! (lambda (xs)
                (do
                  (mut i 0)
                  (while (< i 32)
                    (do
                      (set! i (+ (get i xs) 1) xs)
                      (alter! i (+ i 1))))
                  xs)))
             (bump! [1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16
                     17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32])",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let fn_start = wat
            .find("(func $v_bump_bang_")
            .expect("bump! function should exist");
        let fn_end = wat[fn_start + 1..]
            .find("\n  (func ")
            .map(|offset| fn_start + 1 + offset)
            .unwrap_or(wat.len());
        let fn_wat = &wat[fn_start..fn_end];
        let fast_start = fn_wat
            .rfind("\n    else\n")
            .expect("fast branch should exist");
        let fast_wat = &fn_wat[fast_start..];
        let loop_start = fast_wat
            .find("loop\n    local.get 1")
            .expect("constant-bound fast loop should exist");
        let loop_wat = &fast_wat[loop_start..];

        assert!(
            fn_wat.contains("call $vec_len"),
            "constant-bound fast path should guard vector length once, got:\n{}",
            fn_wat
        );
        assert!(
            loop_wat.contains("i32.store"),
            "constant-bound replacement set! should lower to a raw store, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_materialize_i32"),
            "constant-bound replacement loop should not materialize inside the loop, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_set_scalar_materialized_i32"),
            "constant-bound replacement loop should not call scalar set helper inside the loop, got:\n{}",
            loop_wat
        );
    }

    #[test]
    fn test_wat_inclusive_constant_bound_replacement_loop_hoists_scalar_data_pointer_for_set() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "(do
              (let fill (lambda ()
                (do
                  (let xs [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0])
                  (mut i 0)
                  (while (<= i 32)
                    (do
                      (set! i 1 xs)
                      (alter! i (+ i 1))))
                  xs)))
              (fill))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let fn_start = wat
            .find("(func $v_fill")
            .expect("fill function should exist");
        let fn_wat = &wat[fn_start..];
        let fast_start = fn_wat
            .rfind("\n    else\n")
            .expect("guarded fast branch should exist");
        let fast_wat = &fn_wat[fast_start..];
        let loop_start = fast_wat.find("loop").expect("loop should exist");
        let loop_wat = &fast_wat[loop_start..];

        assert!(
            loop_wat.contains("i32.store"),
            "inclusive constant-bound replacement set! should lower to a raw store, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_materialize_i32"),
            "inclusive constant-bound replacement loop should not materialize inside the loop, got:\n{}",
            loop_wat
        );
        assert!(
            !loop_wat.contains("call $vec_set_scalar_materialized_i32"),
            "inclusive constant-bound replacement loop should not call scalar set helper inside the loop, got:\n{}",
            loop_wat
        );
    }

    #[test]
    fn test_wat_repeated_scalar_set_avoids_eager_materialization_in_do_sequence() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "1");
        let expr = crate::parser::build(
            "(let fill! (lambda (xs)
                (do
                  (set! 0 1 xs)
                  (set! 1 2 xs)
                  xs)))
             fill!",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let fn_start = wat
            .find("(func $v_fill_bang_")
            .expect("fill! function should exist");
        let fn_end = wat[fn_start + 1..]
            .find("\n  (func ")
            .map(|offset| fn_start + 1 + offset)
            .unwrap_or(wat.len());
        let fn_wat = &wat[fn_start..fn_end];

        assert_eq!(
            fn_wat.matches("call $vec_materialize_i32").count(),
            0,
            "ordinary replacements should not eagerly materialize, got:\n{}",
            fn_wat
        );
        assert_eq!(
            fn_wat.matches("call $vec_set_scalar_i32").count(),
            1,
            "only the first uncertain replacement should retain a generic fallback, got:\n{}",
            fn_wat
        );
    }

    #[test]
    fn test_wat_guarded_constant_scalar_param_sets_use_raw_fast_branch() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let expr = crate::parser::build(
            "(let fill! (lambda (xs)
                (do
                  (set! 0 1 xs)
                  (set! 1 2 xs)
                  xs)))
             fill!",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let fn_start = wat
            .find("(func $v_fill_bang_")
            .expect("fill! function should exist");
        let fn_end = wat[fn_start + 1..]
            .find("\n  (func ")
            .map(|offset| fn_start + 1 + offset)
            .unwrap_or(wat.len());
        let fn_wat = &wat[fn_start..fn_end];
        let fast_start = fn_wat
            .rfind("\n    else\n")
            .expect("guarded fast branch should exist");
        let fast_wat = &fn_wat[fast_start..];

        assert!(
            fn_wat.contains("i32.load"),
            "guarded param fast path should check vector length once, got:\n{}",
            fn_wat
        );
        assert!(
            fast_wat.contains("i32.store"),
            "guarded param fast path should raw-store scalar replacements, got:\n{}",
            fast_wat
        );
        assert_eq!(
            fast_wat.matches("call $vec_materialize_i32").count(),
            0,
            "guarded param fast path should require an already-materialized vector, got:\n{}",
            fast_wat
        );
        assert!(
            !fast_wat.contains("call $vec_set_scalar_materialized_i32"),
            "guarded param fast path should not call scalar set helper, got:\n{}",
            fast_wat
        );
    }

    #[test]
    fn test_wat_guarded_constant_scalar_param_sets_survive_tail_body_lowering() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let expr = crate::parser::build(
            "(let fill! (lambda (choose xs)
                (if choose
                    (do
                      (set! 0 1 xs)
                      (set! 1 2 xs)
                      (+ (get 0 xs) (get 1 xs)))
                    0)))
             fill!",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let fn_start = wat
            .find("(func $v_fill_bang_")
            .expect("fill! function should exist");
        let fn_end = wat[fn_start + 1..]
            .find("\n  (func ")
            .map(|offset| fn_start + 1 + offset)
            .unwrap_or(wat.len());
        let fn_wat = &wat[fn_start..fn_end];

        assert!(
            fn_wat.contains("i32.load"),
            "scalar-returning tail-emitted bodies should retain the guarded vector fast path, got:\n{}",
            fn_wat
        );
        assert!(
            fn_wat.contains("i32.const 1447380017"),
            "guarded fast path should check for an already-materialized scalar vector, got:\n{}",
            fn_wat
        );
        assert!(
            !fn_wat.contains("call $vec_materialize_i32"),
            "guarded fast path should not call the materializer on every invocation, got:\n{}",
            fn_wat
        );
        assert!(
            fn_wat.contains("i32.store"),
            "scalar-returning guarded body should contain raw replacement stores, got:\n{}",
            fn_wat
        );
        assert!(
            !fn_wat.contains("call $vec_set_scalar_materialized_i32"),
            "scalar set helpers should be isolated in the cold fallback function, got:\n{}",
            fn_wat
        );
        assert!(
            wat.contains("(func $__que_scalar_set_fallback_v_fill_bang_"),
            "guarded tail lowering should emit a separate cold fallback function, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_recursive_guarded_scalar_param_uses_private_fast_worker() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let source = r#"
(letrec fill! (lambda (n xs)
  (if (= n 0)
      (get 0 xs)
      (do
        (set! 0 n xs)
        (fill! (- n 1) xs)))))
(fill! 3 [0])
"#;
        let wat = compile_std_program_to_wat(source, true);
        let public = named_wat_function(&wat, "v_fill_bang_");
        let fast = named_wat_function(&wat, "__que_scalar_set_fast_v_fill_bang_");

        assert!(
            public.contains("call $__que_scalar_set_fast_v_fill_bang_")
                && public.contains("i32.load"),
            "the public entry should guard once and enter the private worker:\n{public}"
        );
        assert!(
            fast.contains("i32.store")
                && !fast.contains("call $vec_len")
                && !fast.contains("i32.const 1447380017"),
            "the recursive worker should retain only the proven-fast body:\n{fast}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "1"
        );
    }

    #[test]
    fn test_wat_recursive_scalar_param_append_uses_guarded_fast_worker() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let source = r#"
(letrec append-n! (lambda (n xs)
  (if (= n 0)
      xs
      (do
        (push! n xs)
        (append-n! (- n 1) xs)))))
(append-n! 3 [])
"#;
        let wat = compile_std_program_to_wat(source, true);
        let public = named_wat_function(&wat, "v_append_dash_n_bang_");
        let fast = named_wat_function(&wat, "__que_scalar_set_fast_v_append_dash_n_bang_");

        assert!(
            public.contains("call $__que_scalar_set_fast_v_append_dash_n_bang_")
                && public.contains("i32.const 1447380017"),
            "the public append helper should guard the vector representation once:\n{public}"
        );
        assert!(
            fast.contains("i32.gt_s")
                && fast.contains("i32.store")
                && !fast.contains("call $vec_set_scalar_i32"),
            "the private worker should inline append when capacity remains:\n{fast}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "[3 2 1]"
        );
    }

    #[test]
    fn test_wat_recursive_guard_does_not_cover_changed_vector_argument() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let _tco = ScopedEnvVar::set("QUE_TCO", "aggressive");
        let source = r#"
(letrec consume! (lambda (n xs)
  (if (= n 0)
      0
      (do
        (set! 0 n xs)
        (consume! (- n 1) (cdr xs))))))
consume!
"#;
        let wat = compile_std_program_to_wat(source, true);
        assert!(
            !wat.contains("__que_scalar_set_fast_v_consume_bang_"),
            "changing a guarded vector argument must disable the recursive fast worker:\n{wat}"
        );
    }

    #[test]
    fn test_wat_guarded_scalar_param_respects_mutating_helpers_without_bang_names() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let source = r#"
(let shrink (lambda xs (pop! xs)))
(let replace-after-shrink! (lambda xs
  (do
    (shrink xs)
    (set! 1 9 xs)
    xs)))
(replace-after-shrink! [1 2])
"#;
        let wat = compile_std_program_to_wat(source, false);
        let function = named_wat_function(&wat, "v_replace_dash_after_dash_shrink_bang_");
        let shrink_call = function
            .find("call $v_shrink")
            .expect("the helper mutation should remain in the function");
        let fresh_guard = function
            .find("i32.const 1447380017")
            .expect("the generic set path should classify the post-mutation vector");
        assert!(
            shrink_call < fresh_guard
                && function.contains("call $vec_set_scalar_i32")
                && !wat.contains("__que_scalar_set_fast_v_replace_dash_after_dash_shrink_bang_"),
            "the mutation effect, not a helper-name suffix, must prevent an entry-hoisted stale-length guard:\n{function}"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked(source, true),
            "[1 9]"
        );
    }

    #[test]
    fn test_runtime_guarded_scalar_returning_param_set_keeps_short_vector_append_semantics() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let result = run_program_output_unlocked(
            "(let fill! (lambda (xs)
                (if true
                    (do (set! 0 1 xs) (set! 1 2 xs) (length xs))
                    0)))
             (fill! [])",
        );

        assert_eq!(result, "2");
    }

    #[test]
    fn test_runtime_guarded_scalar_returning_param_set_materializes_vector_views_in_fallback() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let result = run_program_output_with_std_and_opts_unlocked(
            "(let fill! (lambda (xs)
                (if true
                    (do
                      (set! 0 1 xs)
                      (set! 1 2 xs)
                      (+ (get 0 xs) (get 1 xs)))
                    0)))
             (let base [9 0 0 9])
             (let view (slice 1 3 base))
             {(fill! view) view base}",
            true,
        );

        assert_eq!(result, "{ 3 { [1 2] [9 0 0 9] } }");
    }

    #[test]
    fn test_runtime_guarded_constant_scalar_param_set_keeps_short_vector_append_semantics() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let result = run_program_output_unlocked(
            "(let fill! (lambda (xs) (do (set! 0 1 xs) (set! 1 2 xs) xs)))
             (fill! [])",
        );

        assert_eq!(result, "[1 2]");
    }

    #[test]
    fn test_runtime_dynamic_scalar_set_keeps_append_at_length_semantics() {
        let result = run_program_output(
            "((lambda (do (let xs [1 2]) (mut i (length xs)) (set! i 3 xs) xs)))",
        );

        assert_eq!(result, "[1 2 3]");
    }

    #[test]
    fn test_runtime_dynamic_scalar_param_set_keeps_append_at_length_semantics_under_opt() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let result = run_program_output_unlocked(
            "(let append-at! (lambda (i value xs) (do (set! i value xs) xs)))
             (let xs [])
             (append-at! (length xs) 1 xs)
             (append-at! (length xs) 2 xs)
             xs",
        );

        assert_eq!(result, "[1 2]");
    }

    #[test]
    fn test_runtime_unchecked_compound_loop_condition_preserves_hoisted_vector_data() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _bounds = ScopedEnvVar::set("QUE_BOUNDS_CHECK", "0");
        let result = run_program_output_with_std_and_opts_unlocked(
            r#"
(let parse2 (lambda (raw)
  (let parts (split "\"value\":" raw))
  (let value (get 1 parts))
  (mut i 0)
  (mut result 0)
  (while (and (< i (length value)) (digit? (get i value)))
    (alter! result (+ (* result 10) (as (-# (get i value) '0') Int)))
    (alter! i (+ i 1)))
  (+ result (* (length parts) 0))))
(parse2 "{\"value\":21}")
"#,
            true,
        );

        assert_eq!(result, "21");
    }

    #[test]
    fn test_wat_scalar_set_on_slice_keeps_materializing_runtime() {
        let expr = crate::parser::build(
            "((lambda (do (let xs [1 2]) (let ys (cdr 1 xs)) (set! 0 3 ys) ys)))",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");

        assert!(
            wat.contains("call $vec_materialize_i32"),
            "constant-index scalar set! on a slice/view should materialize before direct replacement, got:\n{}",
            wat
        );
        assert!(
            wat.contains("i32.store"),
            "constant-index scalar set! on a slice/view should emit a direct store after materialization, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_hidden_scalar_store_inlines_builder_store_path() {
        let typed = crate::infer::TypedExpression {
            expr: crate::parser::Expression::Apply(vec![
                crate::parser::Expression::Word("__vec_store_i32".to_string()),
                crate::parser::Expression::Apply(vec![
                    crate::parser::Expression::Word("__vec_new_uninit_i32".to_string()),
                    crate::parser::Expression::Int(5),
                ]),
                crate::parser::Expression::Int(0),
                crate::parser::Expression::Int(7),
            ]),
            typ: Some(crate::types::Type::Int),
            effect: crate::infer::EffectFlags::IO,
            children: vec![
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Word("__vec_store_i32".to_string()),
                    typ: None,
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Apply(vec![
                        crate::parser::Expression::Word("__vec_new_uninit_i32".to_string()),
                        crate::parser::Expression::Int(5),
                    ]),
                    typ: Some(crate::types::Type::List(Box::new(crate::types::Type::Int))),
                    effect: crate::infer::EffectFlags::PURE,
                    children: vec![
                        crate::infer::TypedExpression {
                            expr: crate::parser::Expression::Word(
                                "__vec_new_uninit_i32".to_string(),
                            ),
                            typ: None,
                            effect: crate::infer::EffectFlags::PURE,
                            children: Vec::new(),
                        },
                        crate::infer::TypedExpression {
                            expr: crate::parser::Expression::Int(5),
                            typ: Some(crate::types::Type::Int),
                            effect: crate::infer::EffectFlags::PURE,
                            children: Vec::new(),
                        },
                    ],
                },
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Int(0),
                    typ: Some(crate::types::Type::Int),
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Int(7),
                    typ: Some(crate::types::Type::Int),
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
            ],
        };
        let wat = crate::wat::compile_program_to_wat_typed_with_opts(&typed, false)
            .expect("program should compile");

        assert!(
            wat.contains("i32.store"),
            "hidden exact-size scalar stores should inline a direct builder store, got:\n{}",
            wat
        );
        assert!(
            !wat.contains("call $vec_set_scalar_materialized_i32"),
            "hidden exact-size scalar stores should avoid the generic materialized setter runtime, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_discarded_managed_do_expr_releases_without_temp_spill_when_no_alias_locals() {
        let expr = crate::parser::build(
            r#"((lambda
                  (do
                    []
                    0)))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let wat_flat = wat.replace("    ", "");

        assert!(
            wat_flat.contains(
                "call $vec_new_i32\nlocal.set 0\nlocal.get 0\ncall $rc_release_vec\ndrop"
            ),
            "discarded managed do expr should reuse the constructor temp for release, got:\n{}",
            wat
        );
        assert!(
            !wat_flat.contains(
                "call $vec_new_i32\nlocal.set 0\nlocal.get 0\ncall $rc_release_vec\ndrop\nlocal.set 1"
            ),
            "discarded managed do expr should not add an extra spill temp when no managed locals can alias, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_discards_owned_vector_threaded_through_local_recursion() {
        let expr = crate::parser::build(
            r#"(do
              (let build! (lambda n
                (do
                  (let remaining [n])
                  (letrec fill! (lambda out
                    (if (> (get 0 remaining) 0)
                        (do
                          (set! (length out) (get 0 remaining) out)
                          (set! 0 (- (get 0 remaining) 1) remaining)
                          (fill! out))
                        out)))
                  (fill! []))))
              (build! 3)
              0)"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main = wat
            .split("(func (export \"main\")")
            .nth(1)
            .expect("main export should exist");

        assert!(
            main.contains("call $v_build_bang_") && main.contains("call $rc_release_vec"),
            "discarded vector returned through recursive pass-through must be released, got:\n{}",
            main
        );
    }

    #[test]
    fn test_wat_hidden_zeroed_scalar_vector_builtin_compiles_to_runtime_call() {
        let typed = crate::infer::TypedExpression {
            expr: crate::parser::Expression::Apply(vec![
                crate::parser::Expression::Word("__vec_new_zeroed_i32".to_string()),
                crate::parser::Expression::Int(25),
            ]),
            typ: Some(crate::types::Type::List(Box::new(crate::types::Type::Int))),
            effect: crate::infer::EffectFlags::PURE,
            children: vec![
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Word("__vec_new_zeroed_i32".to_string()),
                    typ: None,
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Int(25),
                    typ: Some(crate::types::Type::Int),
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
            ],
        };
        let wat = crate::wat::compile_program_to_wat_typed_with_opts(&typed, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_new_zeroed_i32"),
            "hidden zeroed scalar vector builtin should compile to runtime call, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_hidden_uninit_scalar_vector_builtin_compiles_to_runtime_call() {
        let typed = crate::infer::TypedExpression {
            expr: crate::parser::Expression::Apply(vec![
                crate::parser::Expression::Word("__vec_new_uninit_i32".to_string()),
                crate::parser::Expression::Int(8),
            ]),
            typ: Some(crate::types::Type::List(Box::new(crate::types::Type::Int))),
            effect: crate::infer::EffectFlags::PURE,
            children: vec![
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Word("__vec_new_uninit_i32".to_string()),
                    typ: None,
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
                crate::infer::TypedExpression {
                    expr: crate::parser::Expression::Int(8),
                    typ: Some(crate::types::Type::Int),
                    effect: crate::infer::EffectFlags::PURE,
                    children: Vec::new(),
                },
            ],
        };
        let wat = crate::wat::compile_program_to_wat_typed_with_opts(&typed, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_new_uninit_i32"),
            "hidden uninit scalar vector builtin should compile to runtime call, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_pop_val_builtin_compiles_to_runtime_call() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build("(do (let xs [1 2 3]) (pop-val! xs))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_pop_val_i32"),
            "pop-val! vector builtin should compile to runtime call, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_empty_builtin_uses_constant_time_scalar_clear() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build("(do (let xs [1 2 3]) (empty! xs) (length xs))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_clear_scalar_i32"),
            "empty! on a scalar vector should use O(1) clear, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $vec_pop_i32"),
            "empty! must not lower to a pop loop, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_empty_builtin_releases_managed_vector_elements() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build("(do (let xs [[1] [2]]) (empty! xs) (length xs))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            main_wat.contains("call $vec_clear_i32"),
            "empty! on managed elements must retain release semantics, got:\n{}",
            main_wat
        );
        let clear = named_wat_function(&wat, "vec_clear_i32");
        assert!(
            clear.contains("call $rc_release"),
            "managed clear must release every removed element:\n{clear}"
        );
    }

    #[test]
    fn test_wat_empty_builtin_can_be_used_as_a_function_value() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr =
            crate::parser::build("(do (let xs [1 2 3]) (let clear empty!) (clear xs) (length xs))")
                .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        wat::parse_str(&wat).expect("empty! function value should generate valid WAT");
        assert!(
            wat.contains("i32.const 40") && wat.contains("call $vec_clear_i32"),
            "dynamic empty! must dispatch to clear semantics:\n{wat}"
        );
    }

    #[test]
    fn test_wat_length_of_vector_is_an_inline_header_load() {
        let expr = crate::parser::build("(do (let xs [1 2 3]) (length xs))")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        wat::parse_str(&wat).expect("length program should generate valid WAT");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        assert!(
            !main_wat.contains("call $vec_len"),
            "length should read the vector header directly, got:\n{main_wat}"
        );
        assert!(
            main_wat.contains("i32.load"),
            "inline length should load the logical-length header, got:\n{main_wat}"
        );
    }

    #[test]
    fn test_materialized_scalar_append_keeps_growth_and_evaluation_order() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // The first append fits the requested capacity. The later appends must
        // take the ordinary growth path, without changing observable results.
        assert_eq!(
            run_program_output_unlocked(
                "(do (let xs []) (capacity! 1 xs) (push! 10 xs) (push! 20 xs) (push! 30 xs) xs)",
            ),
            "[10 20 30]"
        );

        // `set!` evaluates its index before its value. A mutating RHS may
        // therefore change the vector before the final write. It must remain
        // on the general path rather than using the append specialization.
        assert_eq!(
            run_program_output_unlocked(
                "(do (let xs []) (push! 1 xs) (set! (length xs) (block (push! 2 xs) 3) xs) xs)",
            ),
            "[1 3]"
        );
    }

    #[test]
    fn test_wat_capacity_builtin_returns_nil_and_uses_runtime_resize() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expr = crate::parser::build("(do (let xs [1 2 3]) (capacity! 1 xs) (push! 4 xs) xs)")
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, false)
            .expect("program should compile");
        wat::parse_str(&wat).expect("capacity! program should generate valid WAT");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];
        assert!(
            main_wat.contains("call $vec_capacity_i32"),
            "capacity! must lower to the backing-store resize primitive, got:\n{main_wat}"
        );
        assert!(
            wat.contains("(func $vec_capacity_i32"),
            "capacity! runtime helper should be emitted, got:\n{wat}"
        );
        assert_eq!(
            run_program_output_unlocked("(do (let xs []) (capacity! 32 xs))"),
            "0",
            "capacity! is a mutation operation and must return the unit value"
        );
        assert_eq!(
            run_program_output_unlocked("(do (let xs [1 2 3]) (capacity! 1 xs) (push! 4 xs) xs)",),
            "[1 2 3 4]",
            "capacity! must still resize the original vector"
        );
        assert_eq!(
            run_program_output_with_std_and_opts_unlocked("(capacity 32 [1 2 3])", true),
            "[1 2 3]",
            "the immutable capacity wrapper must return its fresh copy"
        );
    }

    #[test]
    fn test_wat_set_releases_fresh_managed_call_rhs_after_vector_retain() {
        let expr = crate::parser::build(
            "(do (let make (lambda a (lambda x (+ x a)))) (let xs []) (set! 0 (make 1) xs) 0)",
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");

        assert!(
            wat.contains("call $vec_set_i32") && wat.contains("call $closure_release"),
            "managed set! RHS should be released after vector retain, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_immediate_destructure_of_tuple_returning_local_lambda_avoids_tuple_allocation() {
        let expr = crate::parser
            ::build(
                "(do (let f (lambda x (do (let y (+ x 1)) (tuple y (+ y 1))))) (let { a b } (f 10)) (+ a b))"
            )
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $tuple_new"),
            "immediate destructuring of tuple-returning local lambda should avoid tuple allocation, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_nested_do_sees_outer_tuple_returning_lambda_for_immediate_destructure() {
        let expr = crate::parser
            ::build(
                "(do (let f (lambda x (do (let y (+ x 1)) (tuple y (+ y 1))))) (mut out 0) (while (< out 1) (do (let { a b } (f 10)) (alter! out (+ a b)))) out)"
            )
            .expect("program should build");
        let wat = crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("program should compile");
        let main_start = wat
            .find("(func (export \"main\")")
            .expect("main export should exist");
        let main_wat = &wat[main_start..];

        assert!(
            !main_wat.contains("call $tuple_new"),
            "nested do immediate destructuring should reuse outer tuple-returning lambda def without tuple allocation, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $tuple_fst"),
            "nested do immediate destructuring should avoid tuple fst projection, got:\n{}",
            main_wat
        );
        assert!(
            !main_wat.contains("call $tuple_snd"),
            "nested do immediate destructuring should avoid tuple snd projection, got:\n{}",
            main_wat
        );
    }

    #[test]
    fn test_wat_multi_field_tuple_destructure_of_tuple_returning_lambda_stays_correct() {
        let expr =
            crate::parser::build("(do (let f (lambda x {1 2 3 4 5})) (let { a b c d e } (f 0)) e)")
                .expect("program should build");
        crate::wat::compile_program_to_wat_with_opts(&expr, true)
            .expect("multi-field tuple destructure should compile");
    }

    #[test]
    fn test_runtime_top_level_cell_alias_get_compiles_and_runs() {
        let result = run_program_output_with_std_and_opts(
            r#"(do
                (&mut code "Hello")
                (&alter! code "World")
                (let out (&get code))
                out)"#,
            true,
        );
        assert_eq!(result, "World");
    }

    #[test]
    fn test_runtime_dec_to_string_partial_alias_runs() {
        let result = run_program_output_with_std_and_opts(r#"(Dec->String 1.2)"#, true);
        assert_eq!(result, "1.2");
    }

    #[test]
    fn test_wat_rejects_push_of_closure_into_captured_vector() {
        let program = r#"(do
            (let xs [])
(let f (lambda () (length xs)))
(push! f xs)
0)"#;
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let err = crate::wat::compile_program_to_wat(&wrapped)
            .expect_err("cycle-forming push! should fail at compile time");
        assert!(
            err.contains("compile-time RC cycle check") && err.contains("push!"),
            "expected source-level push! RC cycle error, got: {}",
            err
        );
    }

    #[test]
    fn test_wat_rejects_closure_cycle_hidden_by_aggregate_projection_or_identity_return() {
        for program in [
            r#"(do
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let temporary [f])
                (push! (get 0 temporary) callbacks)
                0)"#,
            r#"(do
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let identity (lambda x x))
                (push! (identity f) callbacks)
                0)"#,
            r#"(do
                (record Holder callback (() -> Int))
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let holder (Holder f))
                (push! (Holder/callback holder) callbacks)
                0)"#,
            r#"(do
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let temporary (Table/new))
                (Table/set! "callback" f temporary)
                (push! (Table/get-unsafe "callback" temporary) callbacks)
                0)"#,
            r#"(do
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let bag (map (lambda (x) x) [f]))
                (push! (get 0 bag) callbacks)
                0)"#,
            r#"(do
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let bag [(lambda () 0) f])
                (push! (get 0 (cdr bag)) callbacks)
                0)"#,
        ] {
            let std_ast = crate::baked::load_ast();
            let wrapped = match std_ast {
                crate::parser::Expression::Apply(items) => {
                    crate::parser::merge_std_and_program(program, items[1..].to_vec())
                        .expect("program should merge with std")
                }
                _ => panic!("std ast should be (do ...)"),
            };
            let err = crate::wat::compile_program_to_wat(&wrapped)
                .expect_err("indirect RC cycle should fail at compile time");
            assert!(
                err.contains("compile-time RC cycle check"),
                "expected RC cycle diagnostic, got: {err}"
            );
        }
    }

    #[test]
    fn test_wat_rejects_cycle_inside_function_before_identity_map_optimization() {
        let program = r#"(do
            (let make (lambda ()
                (let callbacks [])
                (let f (lambda () (length callbacks)))
                (let bag (map (lambda (x) x) [f]))
                (push! (get 0 bag) callbacks)
                (length callbacks)))
            (make))"#;
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        for optimize in [false, true] {
            let err = crate::wat::compile_program_to_wat_with_opts(&wrapped, optimize)
                .expect_err("function-local map cycle should fail before optimization");
            assert!(
                err.contains("compile-time RC cycle check"),
                "expected RC cycle diagnostic with optimize={optimize}, got: {err}"
            );
        }
    }

    #[test]
    fn test_wasm_api_rejects_cycle_inside_function_before_identity_map_optimization() {
        let program = r#"(let make (lambda ()
            (let callbacks [])
            (let f (lambda () (length callbacks)))
            (let bag (map (lambda (x) x) [f]))
            (push! (get 0 bag) callbacks)
            (length callbacks)))
        (make)"#;
        let ptr = crate::wasm_api::wat(program.to_string());
        let len = crate::wasm_api::get_output_len();
        let output = unsafe {
            std::str::from_utf8(std::slice::from_raw_parts(ptr, len))
                .expect("Wasm API output should be UTF-8")
        };
        assert!(
            output.contains("compile-time RC cycle check"),
            "expected Wasm API compilation to reject the cycle, got: {output}"
        );
    }

    #[test]
    fn test_ai_diagnostics_strictly_rejects_unclosed_source() {
        let source = "(let greeting \"hello)";
        let ptr = crate::wasm_api::ai_diagnostics(source.to_string());
        let len = crate::wasm_api::get_output_len();
        let output = unsafe {
            std::str::from_utf8(std::slice::from_raw_parts(ptr, len))
                .expect("AI diagnostics output should be UTF-8")
        };
        let diagnostics: serde_json::Value =
            serde_json::from_str(output).expect("AI diagnostics should be JSON");
        assert!(
            diagnostics
                .as_array()
                .is_some_and(|items| items.iter().any(|item| {
                    item["severity"] == "error"
                        && item["message"]
                            .as_str()
                            .is_some_and(|message| message.contains("unclosed_string_literal"))
                })),
            "strict AI diagnostics should reject incomplete source, got: {output}"
        );
    }

    #[test]
    fn test_ai_wasi_wat_enforces_print_capability() {
        let ptr = crate::wasm_api::ai_wasi_wat(
            "(print! \"capability test\")".to_string(),
            "none".to_string(),
        );
        let len = crate::wasm_api::get_output_len();
        let output = unsafe {
            std::str::from_utf8(std::slice::from_raw_parts(ptr, len))
                .expect("AI WASI output should be UTF-8")
        };
        assert!(
            output.contains("print! requires --allow print"),
            "AI WASI compilation must reject print! without permission, got: {output}"
        );
    }

    #[test]
    fn test_wat_rejects_set_of_inline_closure_into_captured_vector() {
        let expr = crate::parser::build(
            r#"(do
(let xs [(lambda () 0)])
(set! 0 (lambda () (length xs)) xs)
0)"#,
        )
        .expect("program should build");
        let err = crate::wat::compile_program_to_wat(&expr)
            .expect_err("cycle-forming set! should fail at compile time");
        assert!(
            err.contains("compile-time RC cycle check") && err.contains("set!"),
            "expected RC cycle compile error for set!, got: {}",
            err
        );
    }

    #[test]
    fn test_wat_allows_closure_capturing_vector_when_not_stored_back_into_it() {
        let expr = crate::parser::build(
            r#"(do
(let xs [1 2 3])
((lambda () (length xs))))"#,
        )
        .expect("program should build");
        let wat = crate::wat::compile_program_to_wat(&expr).expect("program should compile");
        assert!(
            wat.contains("(func (export \"main\")"),
            "expected successful compilation, got:\n{}",
            wat
        );
    }

    #[test]
    fn test_wat_rejects_wrapper_mutator_that_stores_closure_into_captured_vector() {
        let program = r#"(do
(let save! (lambda f xs (push! f xs)))
(let xs [])
(let f (lambda () (length xs)))
(save! f xs)
0)"#;
        let std_ast = crate::baked::load_ast();
        let wrapped = match std_ast {
            crate::parser::Expression::Apply(items) => {
                crate::parser::merge_std_and_program(program, items[1..].to_vec())
                    .expect("program should merge with std")
            }
            _ => panic!("std ast should be (do ...)"),
        };
        let err = crate::wat::compile_program_to_wat(&wrapped)
            .expect_err("wrapper mutator should inherit RC cycle check");
        assert!(
            err.contains("compile-time RC cycle check") && err.contains("save!"),
            "expected RC cycle compile error for wrapper mutator, got: {}",
            err
        );
    }

    #[test]
    fn test_big_iterations_ref_leak_crash() {
        let test_case = r#"
(let box (lambda value [value]))
(let int box)
(let dec box)
(let bool box)
(let set-box! (lambda x vrbl (set! 0 x vrbl)))
(let =! (lambda x vrbl (set! 0 x vrbl)))
(let &alter! (lambda x vrbl (set! 0 x vrbl)))
(let make-ref (lambda value [value]))
(let &get (lambda vrbl (get 0 vrbl)))

(let boole-set! (lambda x vrbl (set! 0 (if x true false) vrbl)))
(let boole-eqv? (lambda a b (=? (get a) (get b))))
(let true? (lambda vrbl (if (get vrbl) true false)))
(let false? (lambda vrbl (if (get vrbl) false true)))
(let += (lambda n vrbl (&alter! (+ (get vrbl) n) vrbl)))
(let -= (lambda n vrbl (&alter! (- (get vrbl) n) vrbl)))
(let *= (lambda n vrbl (&alter! (* (get vrbl) n) vrbl)))
(let /= (lambda n vrbl (&alter! (/ (get vrbl) n) vrbl)))
(let ++ (lambda vrbl (&alter! (+ (get vrbl) 1) vrbl)))
(let -- (lambda vrbl (&alter! (- (get vrbl) 1) vrbl)))
(let ** (lambda vrbl (&alter! (* (get vrbl) (get vrbl)) vrbl)))


(let +=. (lambda n vrbl (&alter! (+. (get vrbl) n) vrbl)))
(let -=. (lambda n vrbl (&alter! (-. (get vrbl) n) vrbl)))
(let *=. (lambda n vrbl (&alter! (*. (get vrbl) n) vrbl)))
(let /=. (lambda n vrbl (&alter! (/. (get vrbl) n) vrbl)))
(let ++. (lambda vrbl (&alter! (+. (get vrbl) 1.0) vrbl)))
(let --. (lambda vrbl (&alter! (-. (get vrbl) 1.0) vrbl)))
(let **. (lambda vrbl (&alter! (*. (get vrbl) (get vrbl)) vrbl)))

    (let fn (lambda a b (do (let y [a b]) (set! (length y) 10 y) y)))
    (let outer (lambda z (do (let g (fn 1 2)) (length g))))
    (mut bi0 0)
    (while (< bi0 500000) (do
      (outer bi0)
      (alter! bi0 (+ bi0 1))))
    1

    (let mk1 (lambda n (do
      (let v [])
      (mut i 0)
      (while (< i n) (do
        (set! (length v) [i (+ i 1)] v)
        (alter! i (+ i 1))))
      v)))
    (mut bi1 0)
    (while (< bi1 200000) (do
      (let t (mk1 4))
      (length t)
      (alter! bi1 (+ bi1 1))))
    1

    (let mk2 (lambda n (do
      (let v [])
      (mut i 0)
      (while (< i n) (do
        (set! (length v) i v)
        (alter! i (+ i 1))))
      v)))
    (mut bi2 0)
    (while (< bi2 300000) (do
      (let a (mk2 3))
      (let b (mk2 40))
      (+ (length a) (length b))
      (alter! bi2 (+ bi2 1))))
    1

    ; closure captures a vector, closure dies each loop iteration
    (let mk-reader (lambda n (do
      (let xs [])
      (mut i 0)
      (while (< i n) (do
        (set! (length xs) i xs)
        (alter! i (+ i 1))))
      (lambda idx (get idx xs)))))

    (mut bi3 0)
    (while (< bi3 500000) (do
      (let f (mk-reader 8))
      (f 3)
      (alter! bi3 (+ bi3 1))))
    1
    ; closure captures another closure (which captures a vector)
    (let mk-pipeline (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi4 0)
    (while (< bi4 400000) (do
      (let g (mk-pipeline bi4))
      (g 1)
      (alter! bi4 (+ bi4 1))))
    1

    ; closure captures another closure (which captures a vector)
    (let mk-pipeline2 (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi5 0)
    (while (< bi5 400000) (do
      (let g (mk-pipeline2 bi5))
      (g 1)
      (alter! bi5 (+ bi5 1))))
    1
    ; closure captures another closure (which captures a vector)
    (let mk-pipeline3 (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi6 0)
    (while (< bi6 400000) (do
      (let g (mk-pipeline3 bi6))
      (g 1)
      (alter! bi6 (+ bi6 1))))
    1

    ; closure captures another closure (which captures a vector)
    (let mk-pipeline4 (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi7 0)
    (while (< bi7 400000) (do
      (let g (mk-pipeline4 bi7))
      (g 1)
      (alter! bi7 (+ bi7 1))))
    1

    ; closure captures another closure (which captures a vector)
    (let mk-pipeline5 (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi8 0)
    (while (< bi8 400000) (do
      (let g (mk-pipeline5 bi8))
      (g 1)
      (alter! bi8 (+ bi8 1))))
    1

    ; closure captures another closure (which captures a vector)
    (let mk-pipeline6 (lambda n (do
      (let xs [n (+ n 1)])
      (let add-base (lambda x (+ x (get 0 xs))))
      (lambda y (add-base (+ y (get 1 xs)))))))

    (mut bi9 0)
    (while (< bi9 400000) (do
      (let g (mk-pipeline6 bi9))
      (g 1)
      (alter! bi9 (+ bi9 1))))
    1

    ; closure captures nested vectors
    (let mk-grid-reader7 (lambda n (do
      (let rows [])
      (mut i 0)
      (while (< i n) (do
        (set! (length rows) [i (+ i 1) (+ i 2)] rows)
        (alter! i (+ i 1))))
      (lambda j (+ (get 0 (get 0 rows)) (get 1 (get 1 rows)) j)))))

    (mut bi10 0)
    (while (< bi10 250000) (do
      (let r (mk-grid-reader7 4))
      (r 1)
      (alter! bi10 (+ bi10 1))))
    1
    ; same idea as your outer/fn pattern but closure-returning inner
    (let make2 (lambda a b (do
      (let y [a b])
      (set! (length y) 10 y)
      (lambda k (+ (length y) k)))))

    (let outer2 (lambda z (do
      (let g (make2 1 2))
      (g z))))

    (mut bi11 0)
    (while (< bi11 500000) (do
      (outer2 bi11)
      (alter! bi11 (+ bi11 1))))
    1

    ; vector fn clean up
    (let build-fns (lambda n (do
      (let fs [])
      (mut i 0)
      (while (< i n) (do
        (let idx i)
        (set! (length fs) (lambda x (+ x idx)) fs)
        (alter! i (+ i 1))))
      fs)))

    (let sum-call (lambda fs n (do
      (integer acc 0)
      (mut i 0)
      (while (< i n) (do
        (let f (get i fs))
        (&alter! (+ (&get acc) (f 1)) acc)
        (alter! i (+ i 1))))
      (get acc))))

    (let once (sum-call (build-fns 5) 5))

    (mut bi12 0)
    (while (< bi12 50000) (do
      (let fs (build-fns 16))
      (sum-call fs 16)
      (alter! bi12 (+ bi12 1))))

    (= once 15)"#;

        assert_eq!(
            run_program_output(test_case),
            "true",
            "expected stress loop to finish without memory trap"
        );
    }
    #[test]
    fn test_set_ref_vector_stress_no_leak_crash() {
        let source = r#"(do
(let x [[]])
(mut i 0)
(while (< i 300000) (do
  (set! 0 [] x)
  (alter! i (+ i 1))))
1)"#;
        assert_eq!(
            run_program_output(source),
            "1",
            "expected stress loop to finish without memory trap"
        );
    }

    #[test]
    fn test_correctness() {
        let _lock = runtime_exec_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _wasi = ScopedEnvVar::set("QUE_WASI_HOST", "1");
        let _result = ScopedEnvVar::set("QUE_WASI_NO_RESULT", "0");
        let test_cases = [
            ("nil", "0"),
            ("(+ 1 2)", "3"),
            ("(sum [ 1 2 ])", "3"),
            ("\"Hello world\"", "Hello world"),
            (
                r#"(let A [false (and (= 1 2) (> 3 3))]) ; => [false false] Correct
(let B [false (or (= 1 2) (> 3 3))]) ; => [true false] Wrong
(and (=? (get 0 A) (get 0 B)) (=? (get 1 A) (get 1 B)))"#,
                "true",
            ),
            (
                r#"(let samples [
        "(())"    ; result in floor 0.
        "()()"    ; result in floor 0.
        "((("     ; result in floor 3.
        "(()(()(" ; result in floor 3.
        "))(((((" ; also results in floor 3.
        "())"     ; result in floor -1 (the first basement level).
        "))("     ; result in floor -1 (the first basement level).
        ")))"     ; result in floor -3.
        ")())())" ; result in floor -3.
])
(let solve (lambda input (- (count/char '(' input) (count/char ')' input))))
(map solve samples)"#,
                "[0 0 3 3 3 -1 -1 -3 -3]",
            ),
            (
                r#"(let last-stone-weight (lambda stones (do
  (let max-cmp (lambda a b (> a b)))
  (let heap (Vector->Heap max-cmp stones))
  (letrec tail-call/smash?! (lambda t
    (if (> (length heap) 1)
      (do
        (let y (Heap/peek! heap))
        (Heap/pop! max-cmp heap)
        (let x (Heap/peek! heap))
        (Heap/pop! max-cmp heap)
        (if (!= x y)
          (Heap/push! (- y x) max-cmp heap))
        (tail-call/smash?! t))
        false)))
  (tail-call/smash?! true)
  (if (> (length heap) 0) (Heap/peek! heap) Int))))

[(last-stone-weight [ 2 7 4 1 8 1 ]) (last-stone-weight [ 1 ])]"#,
                "[1 1]",
            ),
            (
                r#"(let has-groups? (lambda deck
  (do
    (let chars (|> deck
                    (lambda __std_arg0 (map Integer->String __std_arg0))
                    (Table/count)
                    (Table/entries)
                    (lambda __std_arg0 (map snd __std_arg0))))

    (let counts (as chars [Int]))
    (> (reduce gcd (first counts) counts) 1)
    )))

[
    (has-groups? [ 1 2 3 4 4 3 2 1 ]) ; Output/ true
    (has-groups? [ 1 1 1 2 2 2 3 3 ]) ; Output/ false
]
"#,
                "[true false]",
            ),
            (
                r#"
            (let find-missing-numbers (lambda nums (|>
    (range 1 (length nums))
    (lambda xs (map Integer->String xs))
    (Vector->Set)
    (lambda all
      (Set/difference (|> nums (map Integer->String) (Vector->Set)) all))
    (flat)
    (lambda __std_arg0 (map Chars->Integer __std_arg0)))))

[
    (find-missing-numbers [ 4 3 2 7 8 2 3 1 ]) ; Output/ [5 6]
    (find-missing-numbers [ 1 1 ])             ; Output/ [2]
]
            "#,
                "[[5 6] [2]]",
            ),
            (
                r#"(let has-trailing-zeros? (lambda nums (>= (count (lambda x (= (% x 2) 0)) nums) 2)))

[(has-trailing-zeros? [ 1 2 3 4 5 ]) ; Should return true
 (has-trailing-zeros? [ 2 4 8 16 ]) ; Should return true
 (has-trailing-zeros? [ 1 3 5 7 9 ]) ; Should return false
 (has-trailing-zeros? [ 1 2 ])]  ; Should return false
"#,
                "[true true false false]",
            ),
            (
                r#"(let pillow-holder (lambda n time (do
  (let cycle (- (* 2 n) 2))
  (let t (% time cycle))
  (if (< t n)
    (+ 1 t)
    (- (+ n n -1) t)))))

[(pillow-holder 4 5) (pillow-holder 3 2)]
"#,
                "[2 3]",
            ),
            (
                r#"(let flood-fill! (lambda sr sc color image (do
    (let old (get sr sc image))
    (unless (= old color)
        (do
            (let m (length image))
            (let n (length (first image)))
            (let stack [[sr sc]])
            (while (not-empty? stack) (do
                (let t (last stack))
                (pop! stack)
                (let i (first t))
                (let j (get 1 t))
                (if (and (>= i 0) (< i m) (>= j 0) (< j n) (= (get i j image) old)) (do
                    (set! i j color image)
                    (push! [(+ i 1) j] stack)
                    (push! [(- i 1) j] stack)
                    (push! [i (+ j 1)] stack)
                    (push! [i (- j 1)] stack)
                    nil))))
        nil)))))


(let image [[1 1 1] [1 1 0] [1 0 1]])
(flood-fill! 1 1 2 image)
image
; Output/ [[2 2 2] [2 2 0] [2 0 1]]"#,
                "[[2 2 2] [2 2 0] [2 0 1]]",
            ),
            (
                r#"(let flood-fill! (lambda sr sc color image (do
    (let old (get sr sc image))
    (unless (= old color)
        (do
            (let m (length image))
            (let n (length (get 0 image)))
            (let stack [[sr sc]])
            (while (not-empty? stack) (do
                (let t (last stack))
                (pop! stack)
                (let i (get 0 t))
                (let j (get 1 t))
                (if (and (>= i 0) (< i m) (>= j 0) (< j n) (= (get i j image) old)) (do
                    (set! i j color image)
                    (push! [(+ i 1) j] stack)
                    (push! [(- i 1) j] stack)
                    (push! [i (+ j 1)] stack)
                    (push! [i (- j 1)] stack)
                    nil))))
        nil)))))


(let image [[1 1 1] [1 1 0] [1 0 1]])
(flood-fill! 1 1 2 image)
image
; Output/ [[2 2 2] [2 2 0] [2 0 1]]"#,
                "[[2 2 2] [2 2 0] [2 0 1]]",
            ),
            (
                r#"(let valid-path? (lambda n edges source destination (do
  (if (= source destination) true
    (do
      (let graph (map (lambda _ []) (zeroes n)))
      (for (lambda edge (do
        (let u (get 0 edge))
        (let v (get 1 edge))
        (push! v (get u graph))
        (push! u (get v graph)))) edges)
      (let visited (zeroes n))
      (let queue [source])
      (set! source 1 visited)
      (boolean found false)
      (while (and (not (true? found)) (> (length queue) 0)) (do
        (let current (last queue))
        (pop! queue)
        (if (= current destination)
          (&alter! found true)
          (for (lambda neighbor (do
            (if (= (get neighbor visited) 0)
              (do
                (set! neighbor 1 visited)
                (push! neighbor queue)
                nil)))) (get current graph)))))
      (true? found))))))

[(valid-path? 3 [[ 0 1 ] [ 1 2 ] [ 2 0 ]] 0 2) ; Should return true
 (valid-path? 6 [[ 0 1 ] [ 0 2 ] [ 3 5 ] [ 5 4 ] [ 4 3 ]] 0 5)] ; Should return false"#,
                "[true false]",
            ),
            (
                r#"(let INPUT
"89010123
78121874
87430965
96549874
45678903
32019012
01329801
10456732")
(let yx->key (lambda y x (join ['-'] (map (lambda c [ c ]) [ (as y Char) (as x Char) ]))))
(let parse (lambda input (|> input (lambda __std_arg0 (String->Vector '\n' __std_arg0)) (lambda __std_arg0 (map Chars->Digits __std_arg0)))))
(let part1 (lambda matrix (do
  (let coords (points zero? matrix))
  (reduce (lambda a xs (do
        (integer score 0)
        (let y (first xs))
        (let x (get 1 xs))
        (let visited (buckets 8))
        (let queue (Que/new))
        (let current (get y x matrix))
        (Set/add! (yx->key y x) visited)
        (Que/enque! [ y x ] queue)

        (while (Que/not-empty? queue) (do
            (let element (Que/peek queue))
            (Que/deque! queue )
            (let y (first element))
            (let x (get 1 element))
            (neighborhood neighborhood/von-neumann y x (lambda cell dir dy dx (do
                 (let key (yx->key dy dx))
                 (if (and (= (- cell (get y x matrix)) 1) (not (Set/has? key visited))) (do
                    (if (= cell 9) (do (&alter! score  (+ (&get score) 1)) nil) (do (Que/enque! [ dy dx ] queue) nil))
                    (Set/add! key visited)
                    nil)))) matrix)))

        (+ a (get score)))) 0 coords))))

(let part2 (lambda matrix (do
  (let coords (points zero? matrix))
  (reduce (lambda a xs (do
        (integer score 0)
        (let y (first xs))
        (let x (get 1 xs))
        (let visited (buckets 8))
        (let queue (Que/new))
        (let current (get y x matrix))
        (let root-key (yx->key y x))
        (Table/set! root-key 1 visited)
        (Que/enque! [ y x ] queue)
        (while (Que/not-empty? queue) (do
            (let element (Que/peek queue))
            (let y (first element))
            (let x (get 1 element))
            (if (= (get y x matrix) 9) (&alter! score (+ (&get score) (snd (get (Table/get root-key visited))))))
            (Que/deque! queue)
            (neighborhood neighborhood/von-neumann y x (lambda cell dir dy dx (do
                 (let key (yx->key dy dx))
                 (if (= (- cell (get y x matrix)) 1) (do
                    (Que/enque! [ dy dx ] queue)
                    (if (Table/has? key visited)
                        (Table/set! key (+ (snd (get (Table/get root-key visited))) (snd (get (Table/get key visited)))) visited)
                        (Table/set! key (as (snd (get (Table/get root-key visited))) Int) visited))
                      nil)))) matrix)))
        (+ a (get score)))) 0 coords))))

(let PARSED (parse INPUT))

[(part1 PARSED) (part2 PARSED)]
"#,
                "[36 81]",
            ),
            (
                r#"(let INPUT
"3   4
4   3
2   5
1   3
3   9
3   3")

(let parse (lambda input (|>
                            input
                            (split/lines)
                            (lambda __std_arg0 (map (lambda word (|>
                                                      word
                                                      (split/words)
                                                      (lambda __std_arg0 (filter not-empty? __std_arg0))
                                                      (lambda __std_arg0 (map Chars->Integer __std_arg0)))) __std_arg0)))))

(let part1 (lambda input (do
  (let left (map first input))
  (let right (map (lambda pair (get 1 pair)) input))
  (|> (zip {(sort > left) (sort > right)})
      (map (lambda pair (- (fst pair) (snd pair))))
      (map abs)
      (sum)))))

(let part2 (lambda input (do
  (let left (map first input))
  (let right (map (lambda pair (get 1 pair)) input))
  (|>
    left
    (lambda __std_arg0 (map (lambda l (* l (count (lambda r (= l r)) right))) __std_arg0))
    (sum)))))

(let PARSED (parse INPUT))
[(part1 PARSED) (part2 PARSED)]"#,
                "[11 31]",
            ),
            (
                r#"
(let parse (lambda input (|> input (split/lines) (lambda __std_arg0 (map Chars->Integer __std_arg0)))))
(let part1 (lambda input (do
    (let m (minimum input))
    (|> input
        (lambda __std_arg0 (map (lambda x (- x m)) __std_arg0))
        (sum)))))

 (let part2 (lambda inp (do
    (let copied (copy inp))
    (let input (sort > copied))
    (let m (median input))
    (|> input
        (lambda __std_arg0 (map (lambda x (cond (> x m) (- x m) (< x m) (- m x) 0)) __std_arg0))
        (sum)))))

[(|>
"3
4
7
8"
    (parse)
    (part1)
)
(|>
"2
4
5
6
8"
    (parse)
    (part2)
)]"#,
                "[10 8]",
            ),
            (
                r#"(let xs [1 2 0 4 3 0 5 0])
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let solve! (lambda xs (do
    (integer c 0)
    (let len (length xs))
    (for (lambda x (if (<> x 0) (do
        (set! (get c) x xs)
        (&alter! c (+ (&get c) 1))))) xs)
    (while (< (get c) len) (do
        (set! (get c) 0 xs)
        (&alter! c (+ (&get c) 1))))
    nil)))

(solve! xs)
xs"#,
                "[1 2 4 3 5 0 0 0]",
            ),
            (
                r#"(let naive-sub-array-sum (lambda xs (do
    (let n (length xs))
    (integer out 0)
    (loop/range/exclusive i 0 n (do
        (integer temp 0)
        (loop/range/exclusive j i n (do
            (&alter! temp (+ (&get temp) (get j xs)))
            (&alter! out (+ (&get out) (get temp)))))))
    (&get out))))

(let expert-sub-array-sum (lambda xs (do
    (let n (length xs))
    (integer out 0)
    (loop/range/exclusive i 0 n (&alter! out (+ (&get out) (* (get i xs) (+ i 1) (- n i)))))
    (&get out))))

(let xs [1 4 5 3 2])
[(naive-sub-array-sum xs) (expert-sub-array-sum xs)]
"#,
                "[116 116]",
            ),
            (
                r#"
; Input / [1, 2, 4]
; Output / 125
; Explanation/ 124 + 1 = 125

; Input / [9, 9, 9]
; Output/ 1000
; Explanation/ 999 + 1 = 1000

[
    (+ (Digits->Integer [ 1 2 4 ]) 1)
    (+ (Digits->Integer [ 9 9 9 ]) 1)
]
            "#,
                "[125 1000]",
            ),
            ("(Bits->Integer [ 1 0 0 0 0 0 1 1 0 0 ])", "524"),
            (
                r#"(let xs [ 1 2 3 ])
(let copied (copy xs))
(set! 0 1000 copied)
[ xs copied ]"#,
                "[[1 2 3] [1000 2 3]]",
            ),
            (
                r#"(let sort-array-by-parity2 (lambda nums (if (empty? nums) nums (do
    (let odd [])
    (let even [])
    (let out [])
    (loop/range/exclusive i 0 (length nums) (push! (get i nums) (if (even? i) even odd)))
    (loop/range/exclusive j 0 (length even) (do (push! (get j even) out) (push! (get j odd) out)))
    out))))

[
  (sort-array-by-parity2 [ 4 2 5 7 ])
  (sort-array-by-parity2 [ 2 3 ])
  (sort-array-by-parity2 [ 4 3 ])
]"#,
                "[[4 2 5 7] [2 3] [4 3]]",
            ),
            ("(collinear? [[ 3 8 ] [ 5 10 ] [ 7 12 ]])", "true"),
            (
                r#"(let fn (lambda [ a b c . r ] (+ a b c (product r))))
(fn [ 1 2 3 4 5 6 ])"#,
                "126",
            ),
            (
                r#"(let input "A:+,-,=,=,+,-,=,=,+,-
B:+,=,-,+,+,=,-,+,+,=
C:=,-,+,+,=,-,+,+,=,-
D:=,=,=,+,=,=,=,+,=,=")

(let parse (lambda input (do
(|> input (split/lines) (lambda __std_arg0 (map (lambda x (do
    (let y (split/commas x))
    (set! 0 (get 1 (String->Vector ':' (get 0 y))) y)
    (flat y))) __std_arg0)))
)))

(let app (lambda a x
    (cond (=# x '+') (cons a [(+ (last a) 1)])
    (=# x '-') (cons a [(- (last a) 1)])
    (=# x '=') (cons a [(last a)])
    (cons a [(last a)]))))
(let part1! (lambda xs (do
    (let letters (|> input (split/lines) (lambda __std_arg0 (map first __std_arg0))))
    (|> xs (lambda __std_arg0 (map (lambda x (|> x (lambda __std_arg0 (reduce app [0] __std_arg0)))) __std_arg0))
    (lambda __std_arg0 (map sum __std_arg0))
    (lambda __std_arg0 (map/i (lambda x i [i (+ x 100)]) __std_arg0))
    (lambda rows (sort (lambda a b (> (get 1 a) (get 1 b))) rows))
    (lambda __std_arg0 (map (lambda [i] (get i letters)) __std_arg0))))))
(|> input (parse) (part1!))"#,
                "BDCA",
            ),
            (
                r#"(let palindrome? (lambda str (do
    (let q (Que/new))
    (let s [])

    (for (lambda x (do
        (push! x s)
        (Que/enque! x q))) str)

    (let p? [true])

    (mut i 0)
    (while (< i (/ (length str) 2)) (do
      (if (not (=# (last s) (Que/peek q)))
           (&alter! p? false)
           (do
               (pop! s)
               (Que/deque! q)
               nil))
      (alter! i (+ i 1))))
    (get p?))))

[(palindrome? "racecar") (palindrome? "yes")]"#,
                "[true false]",
            ),
            (
                r#"(let palindrome? (lambda str (do
    (let p? [true])
    (loop/range/exclusive i 0 (/ (length str) 2) (if (not (=# (get i str) (get (- (length str) i 1) str))) (&alter! p? false)))
    (true? p?))))
[(palindrome? "racecar") (palindrome? "yes")]"#,
                "[true false]",
            ),
            (
                r#"(let palindrome? (lambda str (match? str (reverse str))))
[(palindrome? "racecar") (palindrome? "yes")]"#,
                "[true false]",
            ),
            (
                r#"(letrec rev! (lambda xs ys
    (if (empty? xs)
         ys
        (rev! (drop/last 1 xs) (do (push! (at -1 xs) ys) ys)))))
;
(rev! [ 1 2 3 4 5 ] [])"#,
                "[5 4 3 2 1]",
            ),
            (
                r#"
[

(BigInt/digits (BigInt/div (BigInt [ 1 0 ]) (BigInt [ 5 ])))
(BigInt/digits (BigInt/add (BigInt [ 9 9 9 ]) (BigInt [ 1 2 ])))
(BigInt/digits (BigInt/sub (BigInt [ 1 0 1 ]) (BigInt [ 1 1 ])))
(BigInt/digits (BigInt/mul (BigInt [ 2 ]) (BigInt [ 9 9 5 ])))

]
"#,
                "[[2] [1 0 1 1] [9 0] [1 9 9 0]]",
            ),
            (
                r#"(let fn (lambda xs (do
    (integer best 0)
    (integer i 0)
    (integer j (- (length xs) 1))
    (while (<> (get i) (get j)) (do
        (if (> (get (get i) xs) (get (get j) xs)) (do
            (&alter! best (max (* (- (get j) (get i)) (get (get j) xs)) (get best)))
            (&alter! j (- (&get j) 1))) (do
            (&alter! best (max (* (- (get j) (get i)) (get (get i) xs)) (get best)))
            (&alter! i (+ (&get i) 1))))))
    (get best))))

[
    (fn [ 1 8 6 2 5 4 8 3 7 ]) ; 49
    (fn [ 1 1 ]) ; 1
]"#,
                "[49 1]",
            ),
            (
                r#"
(letrec factorial (lambda n total
    (if (BigInt/equal? n BigInt/zero)
        total
        (factorial (BigInt/sub n BigInt/one) (BigInt/mul total n)))))

(let bionomial-coefficient (lambda a b
    (BigInt/div (factorial a BigInt/one)
            (BigInt/mul
                (factorial b BigInt/one)
                (factorial (BigInt/sub a b) BigInt/one)))))

(let m (BigInt [ 2 0 ]))
(let n (BigInt [ 2 0 ]))
(BigInt/digits (bionomial-coefficient (BigInt/add m n) m))
; [Int]
; [1 3 7 8 4 6 5 2 8 8 2 0]"#,
                "[1 3 7 8 4 6 5 2 8 8 2 0]",
            ),
            (
                r#"(letrec fibonacci (lambda n
    (if (< n 2) n
        (+ (fibonacci (- n 1)) (fibonacci (- n 2))))))

(fibonacci 10)"#,
                "55",
            ),
            (
                r#"(let str "
 1 + 2 = 3
 3 + 3 = 6
 8 + -1 = 7
 8 + 1 = 9
 8 + 1 = 10
")
(|>
 str
 (lambda __std_arg0 (String->Vector '\n' __std_arg0))
 (lambda __std_arg0 (filter not-empty? __std_arg0)) ; trim
 (lambda __std_arg0 (map (lambda xs
   (|> xs
     (lambda __std_arg0 (String->Vector ' ' __std_arg0))
     (lambda __std_arg0 (filter not-empty? __std_arg0))
     (lambda __std_arg0 (filter/i (lambda _ i (even? i)) __std_arg0))
     (lambda __std_arg0 (map Chars->Integer __std_arg0)))) __std_arg0))
 (lambda __std_arg0 (map (lambda [ a b c ] (= (+ a b) c)) __std_arg0))
 (lambda __std_arg0 (count (lambda x (eq? x true)) __std_arg0)))"#,
                "4",
            ),
            (
                r#"(let num-rabbits (lambda answers
  (|> answers
      (lambda __std_arg0 (map Integer->String __std_arg0))
      (Table/count)
      (Table/entries)

      (lambda __std_arg0 (reduce (lambda acc { str cnt }
        (+ acc (* (/ (+ cnt (Chars->Integer str)) (+ (Chars->Integer str) 1))
                  (+ (Chars->Integer str) 1)))) 0 __std_arg0))

      )))

[
    (num-rabbits [ 1 1 2 ]) ; Output/ 5
    (num-rabbits [ 10 10 10 ]) ; Output/ 11
]
"#,
                "[5 11]",
            ),
            (
                r#"(let count-apples-and-oranges (lambda s t a b apples oranges (do
          (let helper (lambda xs m (|> xs (lambda __std_arg0 (map (lambda x (+ x m)) __std_arg0)) (lambda __std_arg0 (count (lambda x (and (>= x s) (<= x t))) __std_arg0)))))
          [(helper apples a) (helper oranges b)])))

      (count-apples-and-oranges 7 11 5 15 [ -2 2 1 ] [ 5 -6 ])"#,
                "[1 1]",
            ),
            (
                r#"(let count-points (lambda rings (do
  (let rods (map (lambda _ [false false false]) (zeroes 10))) ; [R, G, B] for each rod
  (let len (length rings))
  (loop/range/exclusive i 0 len (do
    (if (even? i)
      (do
        (let color (get i rings))
        (let rod-char (get (+ i 1) rings))
        (let rod (get (- (Char->Digit rod-char) 0) rods))
        (cond
          (=# color 'R') (set! 0 true rod)
          (=# color 'G') (set! 1 true rod)
          (=# color 'B') (set! 2 true rod)
          nil)))))
  (count (lambda rod (and (get 0 rod) (get 1 rod) (get 2 rod))) rods))))

; Example usage
[(count-points "B0B6G0R6R0R6G9") ; Should return 1
 (count-points "B0R0G0R9R0B0G0") ; Should return 1
 (count-points "G4")] ; Should return 0"#,
                "[1 1 0]",
            ),
            (
                r#"(let part1 (lambda input (|> input
    (lambda xs (cons xs [(first input)]))
    (lambda __std_arg0 (window 2 __std_arg0))
    (lambda __std_arg0 (filter (lambda x (= (get 0 x) (get 1 x))) __std_arg0))
    (lambda __std_arg0 (map first __std_arg0))
    (sum))))
(let part2 (lambda input (|> input
    (lambda xs (cons xs (slice 0 (/ (length input) 2) input)))
    (lambda __std_arg0 (window (+ (/ (length input) 2) 1) __std_arg0))
    (lambda __std_arg0 (filter (lambda x (= (first x) (last x))) __std_arg0))
    (lambda __std_arg0 (map first __std_arg0))
    (sum))))

[
  (|> ["1122" "1111" "1234" "91212129"] (lambda __std_arg0 (map Chars->Digits __std_arg0)) (lambda __std_arg0 (map part1 __std_arg0)))
  (|> ["1212"  "1221" "123425" "123123" "12131415"] (lambda __std_arg0 (map Chars->Digits __std_arg0)) (lambda __std_arg0 (map part2 __std_arg0)))
]"#,
                "[[3 4 0 9] [6 0 4 12 4]]",
            ),
            (
                r#"(let INPUT "0
3
0
1
-3")
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let parse (lambda input (|> input (lambda __std_arg0 (String->Vector '\n' __std_arg0)) (lambda __std_arg0 (map Chars->Integer __std_arg0)))))
(let part1 (lambda ip (do
    (let input (copy ip))
    (integer pointer (get input))
    (integer steps 0)
    (integer index 0)
    (boolean escaped? false)
    (while (false? escaped?) (do
        (set! (get index) (+ (get pointer) 1) input)
        (&alter! index (+ (&get index) (get pointer)))
        (if (in-bounds? (get index) input) (&alter! pointer (get (get index) input)) (&alter! escaped? true))
        (&alter! steps (+ (&get steps) 1))))
    (get steps))))

(let part2 (lambda ip (do
    (let input (copy ip))
    (integer pointer (get input))
    (integer steps 0)
    (integer index 0)
    (boolean escaped? false)
    (while (false? escaped?) (do
        (set! (get index) (+ (get pointer) (if (>= (get pointer) 3) -1 1)) input)
        (&alter! index (+ (&get index) (get pointer)))
        (if (in-bounds? (get index) input) (&alter! pointer (get (get index) input)) (&alter! escaped? true))
        (&alter! steps (+ (&get steps) 1))))
    (get steps))))

[(|> INPUT (parse) (part1)) (|> INPUT (parse) (part2))]"#,
                "[5 10]",
            ),
            (
                r#"
; Kadane's algorithm: returns maximum subarray sum for a vector of Ints
(let max-subarray (lambda xs (do
  (let step (lambda acc x (do
    (let current (max x (+ (get 0 acc) x)))
    (let best (max (get 1 acc) current))
    [ current best ])))

  (let init [ (get 0 xs) (get 0 xs) ]) ; start with first element as current and best
  (let rest (drop/first 1 xs))
  (let result (reduce step init rest))
  (get 1 result))))

; Examples
[
    (max-subarray [ -2 1 -3 4 -1 2 1 -5 4 ]) ; Int -> 6 (subarray [4 -1 2 1])
    (max-subarray [ 1 2 3 ]) ; Int -> 6
    (max-subarray [ -3 -2 -1 ]) ; Int -> -1
]"#,
                "[6 6 -1]",
            ),
            (
                r#"(let ints (lambda xs (map Integer->String xs)))
; examples
[
 (interleave (ints [ 1 2 3 ]) [ "a" "b" "c" ]) ; [ "a" 1 "b" 2 "c" 3 ]
 (interleave [ "x" "y" "z" ] (ints [ 1 2 ]))  ; [ 1 "x" 2 "y" "z" ]
]"#,
                "[[\"a\" \"1\" \"b\" \"2\" \"c\" \"3\"] [\"1\" \"x\" \"2\" \"y\"]]",
            ),
            (
                r#"(let fn (lambda [ a b ] [ x y ]
  (+ (abs (- x a)) (abs (- y b)))))
(fn [ 1 2 ] [ 3 4 ])"#,
                "4",
            ),
            (
                r#"
(let N 9)
(let matrix (|> (zeroes N) (lambda __std_arg0 (map (lambda x (map (lambda _ 0) (zeroes N))) __std_arg0))))
(let add-glider! (lambda y x matrix (do
  (set! (+ x 1) 1 (get (+ y 2) matrix))
  (set! (+ x 2) 1 (get (+ y 2) matrix))
  (set! (+ x 3) 1 (get (+ y 2) matrix))
  (set! (+ x 3) 1 (get (+ y 1) matrix))
  (set! (+ x 2) 1 (get (+ y 0) matrix))
  )))
(add-glider! 0 0 matrix)

; (set! 6 2 1 matrix)
; (set! 5 4 1 matrix)
; (set! 5 3 1 matrix)
; (set! 3 3 1 matrix)

(let gof (lambda matrix (do
  (map/i (lambda arr y (do
    (map/i (lambda cell x (do
      (let score
        (reduce + 0
          (map
            (lambda dir
              (get
                (emod (+ y (get 0 dir)) N)
                (emod (+ x (get 1 dir)) N)
                matrix))
            neighborhood/moore)))
      (cond
        (and (= cell 1) (or (< score 2) (> score 3))) 0
        (and (= cell 1) (or (= score 2) (= score 3))) 1
        (and (= cell 0) (= score 3)) 1
        0))) arr))) matrix))))
(let render (lambda matrix
                  (do (|> matrix
                      (lambda __std_arg0 (map (lambda y
                        (map (lambda x (cond
                                                (= x 0) "."
                                                (= x 1) "*"
                                                "")) y)) __std_arg0))
                              (Matrix->String)))))
(|> matrix (gof) (gof) (gof) (gof) (gof) (gof) (gof) (gof))"#,
                "[[0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0] [0 0 0 0 1 0 0 0 0] [0 0 0 0 0 1 0 0 0] [0 0 0 1 1 1 0 0 0] [0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0]]",
            ),
            (
                r#"(let *RES* 51)
(integer generation 0)
(&mut cells (zeroes *RES*))
(let ruleset [ 0 1 0 1 1 0 1 0 ])
(set! (/ (length (&get cells)) 2) 1 (&get cells))
(let out [])

(let rules (lambda a b c (do
    (let index (Bits->Integer [ a b c ]))
    (get (- 7 index) ruleset))))
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(while (< (get generation) (/ *RES* 2)) (do
    (push! (&get cells) out)
    (let nextgen (copy (&get cells)))
    (loop/range/exclusive i 1 (- (length (&get cells)) 1) (do
        (let left (get 0 (- i 1) cells))
        (let me (get 0 i cells))
        (let right (get 0 (+ i 1) cells))
        (set! i (rules left me right) nextgen)))
    (&alter! cells nextgen)
    (&alter! generation (+ (&get generation) 1))))


(|> out
        (lambda __std_arg0 (map (lambda y
            (map (lambda x (cond
                                    (= x 0) "."
                                    (= x 1) "*"
                                    "")) y)) __std_arg0))
                (Matrix->String))
out

                "#,
                "[[0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0] [0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0] [0 0 0 0 0 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 0 0 0 0 0] [0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 1 0 0 0 0 0] [0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 0 0 0 0 1 0 1 0 0 0 0] [0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0] [0 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 0] [0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0]]",
            ),
            (
                r#"; The Document indicates that you should start at the given coordinates (where you just landed) and face North. Then, follow the provided sequence: either turn left (L) or right (R) 90 degrees, then walk forward the given number of blocks, ending at a new intersection.
; Following R2, L3 leaves you 2 blocks East and 3 blocks North, or 5 blocks away.
; R2, R2, R2 leaves you 2 blocks due South of your starting position, which is 2 blocks away.
; R5, L5, R5, R3 leaves you 12 blocks away.

(let parse (lambda input
    (|>
        input
        (Vector/cons [','])
        (String->Vector ' ')
        (map (lambda x (drop/last 1 x)))
        (map (lambda [ D . M ] [ (Char->Int D) (Chars->Integer M) ])))))
(let delta/pairs (lambda [ y x ] (+ (abs y) (abs x))))
(let part1 (lambda input (|> input
    (reduce (lambda [ y x a ] [ D M ] (do
                                (let F (% (+ a (if (=# (Int->Char D) 'R') 1 3)) 4))
                                (cond
                                    (= F 0) [y (+ x M) F]
                                    (= F 1) [(- y M) x F]
                                    (= F 2) [y (- x M) F]
                                    (= F 3) [(+ y M) x F]
                                    [ y x a ])))
                                [ 0 0 1 ])
    (delta/pairs))))

; Then, you notice the instructions continue on the back of the Recruiting Document. Easter Bunny HQ is actually at the first location you visit twice.
; For example, if your instructions are R8, R4, R4, R8, the first location you visit twice is 4 blocks away, due East.
; How many blocks away is the first location you visit twice?
(let turn
  (lambda facing D
    (% (+ facing (if (=# (Int->Char D) 'R') 1 3)) 4)))
(let step
  (lambda y x facing
    (cond
      (= facing 0) [(+ y 1) x]
      (= facing 1) [y (+ x 1)]
      (= facing 2) [(- y 1) x]
      (= facing 3) [y (- x 1)]
      [])))
(let point->key
  (lambda y x
    (cons (Integer->String y) "," (Integer->String x))))
(let part2
  (lambda input
    (do
      (integer y 0)
      (integer x 0)
      (integer facing 0) ; North

      (let visited (buckets 128))
      (Table/set! (point->key (get y) (get x)) true visited)

      (integer result 0)

      (for (lambda [ D M ]
          (if (= (get result) 0)
              (do
                (&alter! facing (turn (get facing) D))
                (loop/range/exclusive _ 0 M (if (= (get result) 0)
                        (do
                          (let p (step (get y) (get x) (get facing)))
                          (&alter! y (get 0 p))
                          (&alter! x (get 1 p))

                          (let key (point->key (get y) (get x)))
                          (if (Table/has? key visited)
                              (&alter! result (+ (abs (get y))
                                             (abs (get x))))
                              (Table/set! key true visited)))))))) input)

      (get result))))

{
  (|> ["R2, L3"  "R2, R2, R2" "R5, L5, R5, R3"] (map parse) (map part1))
  (part2 (parse "R8, R4, R4, R8"))
}"#,
                "{ [5 2 12] 4 }",
            ),
            (
                r#"(let INPUT
"7 6 4 2 1
1 2 7 8 9
9 7 6 2 1
1 3 2 4 5
8 6 4 4 1
1 3 6 7 9")

(let parse (lambda input (|> input (split/lines) (lambda __std_arg0 (map (lambda l (|> l (split/words) (lambda __std_arg0 (map Chars->Integer __std_arg0)))) __std_arg0)))))

(let part1 (lambda input (|> input
    (lambda __std_arg0 (filter (lambda line (do
        (let slc
          (map
            (lambda pair (- (fst pair) (snd pair)))
            (zip {(drop/last 1 line) (drop/first 1 line)})))
        ; The levels are either all increasing or all decreasing.
        ; Any two adjacent levels differ by at least one and at most three.
        (or (every? (lambda x (and (>= x 1) (<= x 3))) slc)
            (every? (lambda x (and (<= x -1) (>= x -3))) slc)))) __std_arg0))
    (length))))

(let part2 (lambda input (|> input
                            (lambda __std_arg0 (map (lambda line (|> line
                                (lambda __std_arg0 (map/i (lambda _ i
                                  (|> line (lambda __std_arg0 (filter/i (lambda _ j (not (= i j))) __std_arg0)))) __std_arg0)))) __std_arg0))
                            (lambda __std_arg0 (count (lambda x (positive? (part1 x))) __std_arg0)))))

(let PARSED (parse INPUT))

[(part1 PARSED) (part2 PARSED)]"#,
                "[2 4]",
            ),
            (
                r#"(let fn (lambda { a b } (do
(if (= b 1) [ a  ] [ false ])
b
)))
(fn { true 3 })"#,
                "3",
            ),
            (
                r#"(zip { [ 1 2 3 ] [ true false true ] })"#,
                "[{ 1 true } { 2 false } { 3 true }]",
            ),
            (
                r#"(unzip
    (zip { [ 1 2 3 ] [ true false true ] })
)"#,
                "{ [1 2 3] [true false true] }",
            ),
            (
                r#"(letrec rec (lambda { x y } { _ b } (if (< (+ x y) b) (rec {(+ x 2) (+ y 3)} { true b } ) { false (+ x y) })))
(rec { 1 1 } { true 10 })"#,
                "{ false 12 }",
            ),
            (
                r#"(let INPUT "58:5,3,7,8,9,10,4,5,7,8,8")
(let parse (lambda input (do
  (let parts (|> input (String->Vector ':')))
  (let head (|> (car parts) (Chars->Integer)))
  (let tail (|> (cdr parts) (car) (String->Vector ',') (map Chars->Integer)))
  { head tail })))

(let part1 (lambda { _ nums } (do
(let sword [[-1 (get 0 nums) -1]])
(loop/range/exclusive i 1 (length nums) (do
  (let num (get i nums))
  (boolean placed false)
  (loop/range/exclusive j 0 (length sword) (do
    (let segment (get j sword))
    (cond
        (and (false? placed) (< num (get 1 segment)) (= (get 0 segment) -1)) (do (set! 0 num segment) (&alter! placed true))
        (and (false? placed) (> num (get 1 segment)) (= (get 2 segment) -1)) (do (set! 2 num segment) (&alter! placed true))
        nil)))
    (if (false? placed) (push! [-1 num -1] sword))))
sword)))

(part1 (parse INPUT))"#,
                "[[3 5 7] [4 8 9] [5 10 -1] [-1 7 8] [-1 8 -1]]",
            ),
            (
                r#"(let scan/sum! (lambda b a (push! (+ (last a) b) a)))

(let left-right-sum-diff (lambda input
  (|> (zip {
        (|> input (reduce (lambda a b (do (scan/sum! b a) a)) [0]) (drop/last 1))
        (|> input (reverse) (reduce (lambda a b (do (scan/sum! b a) a)) [0]) (drop/last 1) (reverse))
    })
    (map (lambda { a b } (abs (- a b)))))))

(left-right-sum-diff [ 10 4 8 3 ])"#,
                "[15 1 11 22]",
            ),
            (
                r#"(let maximum/count (lambda xs
      (max
        (count positive? xs)
        (count negative? xs))))

(maximum/count [ -1 -1 1 1 1 -1 1 ])"#,
                "4",
            ),
            (
                r#";    halve :: [T] -> {[T] * [T]}
(let halve (lambda xs (do
          (let half (/ (length xs) 2))
          { (take/first half xs) (drop/first half xs)})))

(halve (range 0 11))"#,
                "{ [0 1 2 3 4 5] [6 7 8 9 10 11] }",
            ),
            (
                r#"(let max-depth (lambda s (|> s
  (filter (lambda x (or (=# x '(') (=# x ')'))))
  (map (lambda x (if (=# x '(') 1 -1)))
  (scan +)
  (maximum))))
(max-depth "(1 + (2 * 3) + ((8)/4))+1")"#,
                "3",
            ),
            (
                r#"(let A { 0 { 42 { false { "" nil } } } })
(let B { 1 { 0 { true { "" nil } } } })
(let C { 2 { 0 { false { "algebraic data types" nil } } } })

(let algebraic (lambda T (do
  (let out [])
  (let kind (fst T))
  (cond
    (= kind 0) (push! (* (fst (snd T)) 10) out)
    (= kind 1) (if (fst (snd (snd T))) (push! -1 out))
    (= kind 2) (push! (count/char 'a' (fst (snd (snd (snd T))))) out)
  nil)
  out)))

(algebraic C)"#,
                "[4]",
            ),
            (
                r#"(let INPUT "L68
L30
R48
L5
R60
L55
L1
L99
R14
L82")
; (let INPUT "R1000")
(let parse (lambda xs
  (|> xs
    (String->Vector '\n')
    (map (lambda [d . r]
      [(if (=# d 'L') -1 1) (Chars->Integer r)])))))

(let part1 (lambda xs
  (snd (reduce (lambda { dial counter } [d r] (do
      (let res (emod (+ dial (* d r)) 100))
      { res (+ counter (Bool->Int (= res 0))) })) { 50 0 } xs))))

(let part2 (lambda xs
  (snd (reduce (lambda { dial counter } [d r] (do
      (let res (emod (+ dial (* d r)) 100))
      (let rng [dial])
      (loop/range/exclusive i 1 r (push! (emod (+ (at -1 rng) (* 1 d)) 100) rng))
      { res (+ counter (count/int 0 rng)) })) { 50 0 } xs))))

[ (part1 (parse INPUT)) (part2 (parse INPUT)) ]"#,
                "[3 6]",
            ),
            (
                r#"(let INPUT "987654321111111
811111111111119
234234234234278
818181911112111")

(let parse (String->Vector '\n'))
(let part1 (lambda parsed (do
  (integer S 0)
  (|> parsed (for (lambda inp (do
    (integer M -infinity)
    (loop/range/exclusive i 0 (length inp) (loop/range/exclusive j i (length inp)
        (if (<> i j)
          (&alter! M (max (get M) (Chars->Integer [(get i inp) (get j inp)]))))))
    (&alter! S (+ (&get S) (get M)))))))
    (&get S))))

(let part2 (lambda parsed (do
  (&mut S BigInt/zero)
  (for (lambda line (do
    (let N (length line))
    (let stack [])
    (loop/range/exclusive i 0 N (do
      (while (and (not (empty? stack)) (<# (at -1 stack) (get i line)) (> (+ (length stack) (- N i)) 12)) (pop! stack))
      (push! (get i line) stack)
      (while (> (length stack) 12) (pop! stack))))
    (&alter! S (BigInt/add (&get S) (BigInt/new stack))))) parsed)
  (&get S))))


{ (part1 (parse INPUT)) (BigInt/digits (part2 (parse INPUT))) }"#,
                "{ 357 [3 1 2 1 9 1 0 7 7 8 6 1 9] }",
            ),
            (
                r#"(let INPUT
"..@@.@@@@.
@@@.@.@.@@
@@@@@.@.@@
@.@@@@..@.
@@.@@@@.@@
.@@@@@@@.@
.@.@.@.@@@
@.@@@.@@@@
.@@@@@@@@.
@.@.@@@.@.")
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let parse (lambda input (|> input (String->Vector '\n') (map (lambda x (map (lambda x (if (=# x '@') 1 0)) x))))))
(let part1 (lambda input (do
  (integer TOTAL 0)
  (loop/range/exclusive y 0 (length input) (do
    (loop/range/exclusive x 0 (length (get 0 input)) (if (= (get y x input) 1) (do
      (integer SUM 0)
      (neighborhood neighborhood/moore y x (lambda cell dir y x (&alter! SUM (+ (&get SUM) cell))) input)
      (if (< (get SUM) 4) (&alter! TOTAL (+ (&get TOTAL) 1))))))))
  (get TOTAL))))

  (let part2 (lambda input (do
    (letrec rec (lambda total (do
        (let rem [])
        (loop/range/exclusive y 0 (length input) (do
        (loop/range/exclusive x 0 (length (get 0 input)) (if (= (get y x input) 1) (do
        (integer ACC 0)
        (neighborhood neighborhood/moore y x (lambda cell dir y x (&alter! ACC (+ (&get ACC) cell))) input)
        (if (< (get ACC) 4) (push! [ y x ] rem)))))))
        (if (empty? rem) total (do
        (for (lambda [y x] (set! x 0 (get y input))) rem)
        (rec (+ total (length rem))))))))
    (rec 0))))

[(part1 (parse INPUT)) (part2 (parse INPUT))]"#,
                "[13 43]",
            ),
            (
                r#"(let INPUT "3-5
10-14
16-20
12-18
*
1
5
8
11
17
32")

(let parse (lambda input (do
  (let [ p1 p2 ] (String->Vector '*' input))
  (let A (drop/last 1 p1))
  (let B (drop/first 1 p2))
  { (map (lambda x (map BigInt/new (String->Vector '-' x))) (String->Vector '\n' A)) (map BigInt/new (String->Vector '\n' B)) })))

(let part1 (lambda { ranges fruits } (length (filter (lambda fruit (some? (lambda [ low high ] (and (BigInt/gte? fruit low) (BigInt/lte? fruit high))) ranges)) fruits))))

(let part2 (lambda { rng _ } (do
  (let ranges (sort (lambda [ a ] [ b  ] (BigInt/lt? a b)) rng))
  (&mut low (get 0 0 ranges))
  (&mut high (get 0 1 ranges))
  (&mut out BigInt/zero)
  (loop/range/exclusive i 1 (length ranges) (do
    (let [ dlow dhigh ] (get i ranges))
    (if (BigInt/gte? (&get high) dlow) (do
      (&alter! low (if (BigInt/lt? (&get low) dlow) (&get low) dlow))
      (&alter! high (if (BigInt/gt? (&get high) dhigh) (&get high) dhigh))) (do
      (&alter! out (BigInt/add (&get out) (BigInt/add (BigInt/sub (&get high) (&get low)) BigInt/one)))
      (&alter! low (get i 0 ranges))
      (&alter! high (get i 1 ranges))))))
  (&alter! out (BigInt/add (&get out) (BigInt/add (BigInt/sub (&get high) (&get low)) BigInt/one)))
  (&get out))))

(let PARSED (parse INPUT))

[[(part1 PARSED)] (BigInt/digits (part2 PARSED))]"#,
                "[[3] [1 4]]",
            ),
            (
                r#"(let INPUT
"123 328  51 64
 45 64  387 23
  6 98  215 314
*   +   *   +  ")
(let parse (lambda input (do
  (let groups (|> input (String->Vector '\n') (map (lambda x (|> x (String->Vector ' ') (filter (lambda x (not (empty? x)))))))))
  (let op (map first (last groups)))
  (pop! groups)
  (let ints (map (lambda x (map BigInt/new x)) groups))
  (let numbers (reduce (lambda a i (do (push! (map (lambda n (get i n)) ints) a) a)) [] (range 0 (- (length (get 0 ints)) 1))))
  {numbers op }
  )))

(let part1 (lambda { numbers op } (reduce (lambda a { op i }
    (BigInt/add a
      (cond
        (=# op '*') (reduce BigInt/mul BigInt/one (get i numbers))
        (=# op '+') (reduce BigInt/add BigInt/zero (get i numbers))
        BigInt/zero
      ))) BigInt/zero (zip { op (range 0 (length op)) }))))
(BigInt/digits (part1 (parse INPUT)))"#,
                "[4 2 7 7 5 5 6]",
            ),
            (
                r#"
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let INPUT
".......S.......
...............
.......^.......
...............
......^.^......
...............
.....^.^.^.....
...............
....^.^...^....
...............
...^.^...^.^...
...............
..^...^.....^..
...............
.^.^.^.^.^...^.
...............")
(let parse (lambda input (String->Vector '\n' input)))
(let part1 (lambda input (do
  (integer total 0)
  (let visited [[] [] [] [] [] [] [] [] []])
  (let queue (Que/new))
  (let start (points (lambda x (=# x 'S')) input))
  (Que/enque! (get 0 start) queue)
  (while (Que/not-empty? queue) (do
    (let current (Que/peek queue))
    (Que/deque! queue)
    (let [ y x ] current)
    (let key (cons (Integer->String y) "-" (Integer->String x)))
    (if (and (Matrix/in-bounds? y x input) (not (Set/has? key visited))) (do
        (Set/add! key visited)
        (if (=# (get y x input) '^') (do
          (&alter! total (+ (&get total) 1))
          (Que/enque! [ y (+ x 1) ] queue)
          (Que/enque! [ y (- x 1) ] queue)) (Que/enque! [ (+ y 1) x ] queue))))))
  (get total))))
(let part2 (lambda input (do
  (integer total 0)
  (let queue (Que/new))
  (let start (first (points (lambda x (=# x 'S')) input)))
  (Que/enque! [(get 0 start) (get 1 start) 1] queue)
  (while (Que/not-empty? queue) (do
    (let current (Que/peek queue))
    (Que/deque! queue)
    (let [ y x c ] current)
    (if (Matrix/in-bounds? y x input) (do
        (if (=# (get y x input) '^') (do
            (Que/enque! [ y (+ x 1) c ] queue)
            (Que/enque! [ y (- x 1) c ] queue))
            (Que/enque! [ (+ y 1) x c ] queue)))
        (&alter! total (+ (&get total) c)))))
  (get total))))
(let PARSED (parse INPUT))
[(part1 PARSED) (part2 PARSED)]"#,
                "[21 40]",
            ),
            (
                r#"(let INPUT
".......S.......
...............
.......^.......
...............
......^.^......
...............
.....^.^.^.....
...............
....^.^...^....
...............
...^.^...^.^...
...............
..^...^.....^..
...............
.^.^.^.^.^...^.
...............")
(let parse (lambda input (String->Vector '\n' input)))
(let solution (lambda input (do
  (let data (map (lambda x (map identity x)) input))
  (&mut beam BigInt/zero)
  (let timeline (map (lambda _ BigInt/zero) (zeroes (length (get 0 data)))))
  (loop/range/exclusive y 0 (length data) (do
    (let line (get y data))
    (loop/range/exclusive x 0 (length line) (do
      (let c (get x line))
      (cond
        (=# c 'S') (do
          (set! x '|' (get (+ y 1) data))
          (set! x BigInt/one timeline))
        (=# c '^') (if (and (> (- y 1) 0) (=# (get (- y 1) x data) '|')) (do
          (set! (- x 1) '|' (get y data))
          (set! (+ x 1) '|' (get y data))
          (&alter! beam (BigInt/add (&get beam) BigInt/one))
          (set! (- x 1) (BigInt/add (get (- x 1) timeline) (get x timeline)) timeline)
          (set! (+ x 1) (BigInt/add (get (+ x 1) timeline) (get x timeline)) timeline)
          (set! x BigInt/zero timeline)
        ))
        (=# c '.') (if (and (> (- y 1) 0) (=# (get (- y 1) x data) '|')) (do
          (set! x '|' (get y data)))))))))
  [(BigInt/digits (&get beam)) (BigInt/digits (BigInt/sum timeline))])))

(solution (parse INPUT))"#,
                "[[2 1] [4 0]]",
            ),
            (r#"[ (floor 1.23) (ceil 14.235) (ceil -1.2) ]"#, "[1 15 -1]"),
            (
                r#"(let INPUT "162,817,812
57,618,57
906,360,560
592,479,940
352,342,300
466,668,158
542,29,236
431,825,988
739,650,466
52,470,668
216,146,977
819,987,18
117,168,530
805,96,715
346,949,466
970,615,88
941,993,340
862,61,35
984,92,344
425,690,689")
(let distance/three-d (lambda [ x1 y1 z1 ] [ x2 y2 z2 ] (+ (square (- x2 x1)) (square (- y2 y1)) (square (- z2 z1)))))
(let parse (lambda input (|> input (String->Vector '\n') (map (lambda x (|> x (String->Vector ',') (map Chars->Integer)))))))
(let part1 (lambda input (do
  (let len (length input))
  (let dist [])
  (loop/range/exclusive i 0 len (do
    (loop/range/exclusive j i len (if (<> i j)
      (push! { [ i j ] (abs (distance/three-d (get i input) (get j input))) } dist)))))
  (sort! (lambda { _ d1 } { _ d2 } (< d1 d2)) dist)
  (let edges (map fst dist))
  (let parent (range 0 (- (length input) 1)))
  (letrec root (lambda i (if (= (get i parent) i) i (root (get i parent)))))
  (let merge (lambda a b (set! (root a) (root b) parent)))
  (for (lambda [ a b ] (merge a b)) (take/first 10 edges))
  (|>
    (range 0 (- (length input) 1))
    (reduce (lambda a b (do
      (let i (root b))
      (set! i (+ (get i a) 1) a)
      a))
    (zeroes (length input)))
    (sort >)
    (take/first 3)
    (product)))))

(let part2 (lambda input (do
  (let len (length input))
  (let dist [])

  ; compute all pairwise distances
  (loop/range/exclusive i 0 len
    (loop/range/exclusive j (+ i 1) len
      (push! { [i j] (distance/three-d (get i input) (get j input)) } dist)))

  ; sort edges by distance
  (sort! (lambda { _ d1 } { _ d2 } (< d1 d2)) dist)
  (let edges (|> dist (map fst)))

  ; initialize union-find
  (let parent (range 0 len))
  (let size (map (lambda i 1) parent))
  (integer components len)

  ; root with path compression
  (letrec root! (lambda i
      (if (= (get i parent) i) i
          (do
            (set! i (root! (get i parent)) parent)
            (get i parent)))))

  ; merge with size tracking
  (let merge (lambda a b (do
        (let ra (root! a))
        (let rb (root! b))
        (if (<> ra rb) (do
              (if (< (get ra size) (get rb size))
                  (do
                    (set! ra rb parent)
                    (set! rb (+ (get rb size) (get ra size)) size))
                  (do
                    (set! rb ra parent)
                    (set! ra (+ (get ra size) (get rb size)) size)))
              (&alter! components (- (&get components) 1))
              true)
            false))))

  ; walk edges until all connected
  (integer answer 0)
  (for (lambda [ a b ]
      (if (and (= (get answer) 0) (merge a b) (= (get components) 1))
                (&alter! answer (* (get 0 (get a input)) (get 0 (get b input)))))) edges)
  (get answer))))

[(part1 (parse INPUT)) (part2 (parse INPUT))]"#,
                "[40 25272]",
            ),
            (
                r#"(let INPUT "7,1
11,1
11,7
9,7
9,5
2,5
2,3
7,3")
(let parse (lambda input (|> input (String->Vector '\n') (map (lambda x (|> x (String->Vector ',') (map Chars->Integer)))))))
(let part1 (lambda input (do
  (let pairs (combination/pairs input))
  (let rect (lambda [ x1 y1 ] [ x2 y2 ] (* (+ 1 (abs (- x1 x2))) (+ 1 (abs (- y1 y2))))))
 (|> pairs (map (lambda { a b } (rect a b))) (maximum)))))

[(part1 (parse INPUT))]"#,
                "[50]",
            ),
            (
                "{  (mean/dec (range/dec 1 10)) (Dec->Int (mean/dec (range/dec 1 10))) }",
                "{ 5.5 5 }",
            ),
            (
                "{ (map Dec->Int (range/dec 1 10)) (map Int->Dec (range/int 1 10)) }",
                "{ [1 2 3 4 5 6 7 8 9 10] [1 2 3 4 5 6 7 8 9 10] }",
            ),
            (
                "(=?
    (=
        (Dec->Int
        (sum/dec (range/dec 0 10)))
        (sum/int (range/int 0 10)))
    (=.
        (Int->Dec
        (sum/int (range/int 0 10)))
        (sum/dec (range/dec 0 10))))",
                "true",
            ),
            (
                r#"(let INPUT "ULL
RRDDD
LURDL
UUUUD")

(let parse (String->Vector '\n'))
(let part1 (lambda input (do
  (let pad [['1' '2' '3'] ['4' '5' '6'] ['7' '8' '9']])
  (let len (- (length pad) 1))
  (let start (first (points (lambda x (=# x '5')) pad)))
  (let L [ 0 -1 ])
  (let R [ 0 1 ])
  (let U [ -1 0 ])
  (let D [ 1 0 ])
  (let N [ 0 0 ])
  (|> input (map (lambda x
        (|> x (map (lambda y
            (cond (=# y 'U') U
                  (=# y 'D') D
                  (=# y 'L') L
                  (=# y 'R') R
                          N)))
            (reduce (lambda a dir (do
              (set! 0 (clamp-range 0 len (+ (get 0 dir) (get 0 start))) start)
              (set! 1 (clamp-range 0 len (+ (get 1 dir) (get 1 start))) start)
              (get (get 0 start) (get 1 start) pad))) '0'))))))))
(let part2 (lambda input (do
  (let pad [['*' '*' '1' '*' '*'] ['*' '2' '3' '4' '*'] ['5' '6' '7' '8' '9'] ['*' 'A' 'B' 'C' '*'] ['*' '*' 'D' '*' '*']])
  (let len (- (length pad) 1))
  (let start (first (points (lambda x (=# x '5')) pad)))
  (let L [ 0 -1 ])
  (let R [ 0 1 ])
  (let U [ -1 0 ])
  (let D [ 1 0 ])
  (let N [ 0 0 ])
  (|> input (map (lambda x
        (|> x (map (lambda y
            (cond (=# y 'U') U
                  (=# y 'D') D
                  (=# y 'L') L
                  (=# y 'R') R
                          N)))
            (reduce (lambda a dir (do
              (let y (+ (get 0 dir) (get 0 start)))
              (let x (+ (get 1 dir) (get 1 start)))
              (unless (and (Matrix/in-bounds? y x pad) (=# (get y x pad) '*')) (do
                 (set! 0 (clamp-range 0 len y) start)
                 (set! 1 (clamp-range 0 len x) start)))
              (get (get 0 start) (get 1 start) pad))) '0'))))))))
[(part1 (parse INPUT)) (part2 (parse INPUT))]"#,
                "[\"1985\" \"5DB3\"]",
            ),
            (
                r#"(let parse (lambda input (|> input (String->Vector '\n') (map (lambda x (|> x (String->Vector ' ') (map (lambda x (filter digit? x))) (filter not-empty?) (map String->Integer)))))))
(let part1 (lambda input (|> input (count (lambda [a b c] (and (> (+ a b) c) (> (+ b c) a) (> (+ a c) b)))))))
(let part2 (lambda input (|> input
  (reduce (lambda a [A B C] (do
    (let [ pa pb pc ] (at -1 a))
    (push! A pa)
    (push! B pb)
    (push! C pc)
    (if (= (length pa) 3) (push! [[] [] []] a))
   a)) [[[] [] []]])
  (filter (lambda x (not (empty? (get 0 x)))))
  (flat)
  (part1))))

[
  (part1 (parse "5 10 25
    330  143  338
    769  547   83"))
  (part2 (parse "  330  143  5
    769  547   10
    930  625  25"))
]"#,
                "[1 2]",
            ),
            (
                r#"(let A (Vector->Set ["Hello" "Darkness" "My" "Old" "Friend"]))
(let B (Vector->Set ["Hello" "Darkness" "My" "New" "Enemy"]))

(|> [
  (Set/intersection A B)
  (Set/difference A B)
  (Set/difference B A)
  (Set/xor A B)
  (Set/union A B)
]
 (map Set/values)
 (reduce cons [])
 (reduce cons [])
 (map box)
 (Table/count)
 (Table/entries)
 (sort (lambda { _ a } { _ b } (> a b)))
 (car)
 (fst))"#,
                "e",
            ),
            (
                r#"(let flood-fill! (lambda sr sc color image (do
    (let old (get sr sc image))
    (unless (= old color)
        (do
        (let m (length image))
        (let n (length (first image)))
        (letrec adj! (lambda r c image (if (and (>= r 0) (< r m) (>= c 0) (< c n) (= (get r c image) old)) (do
                    (set! r c color image)
                    (adj! (+ r 1) c image)
                    (adj! (- r 1) c image)
                    (adj! r (+ c 1) image)
                    (adj! r (- c 1) image)
                nil))))
        (adj! sr sc image)
        nil)))))

(let image [[1 1 1] [1 1 0] [1 0 1]])
(flood-fill! 1 1 2 image)
image
; Output/ [[2 2 2] [2 2 0] [2 0 1]]"#,
                "[[2 2 2] [2 2 0] [2 0 1]]",
            ),
            (
                r#"(letrec fibonacci (lambda n
    (if (< n 2) n (+ (fibonacci (- n 1)) (fibonacci (- n 2))))))
(fibonacci 10)"#,
                "55",
            ),
            (
                r#"(let memo [[] [] [] []])
(letrec fibonacci! (lambda n
    (do
    (let key (Integer->String n))
    (if (< n 2) n (if (Table/has? key memo) (snd (first (Table/get key memo))) (do
      (let res (+ (fibonacci! (- n 1)) (fibonacci! (- n 2))))
      (Table/set! key res memo)
      res))))))
(fibonacci! 10)"#,
                "55",
            ),
            (
                r#"(letrec ackermann (lambda m n
    (cond
        (and (< m 0) (< n 0)) -1
        (= m 0) (+ n 1)
        (and (> m 0) (= n 0)) (ackermann (- m 1) 1)
        (and (> m 0) (> n 0)) (ackermann (- m 1) (ackermann m (- n 1)))
        0)))

(ackermann 2 3)"#,
                "9",
            ),
            (
                r#"(let INPUT "00100
11110
10110
10111
10101
01111
00111
11100
10000
11001
00010
01010")

(let parse
  (lambda input
    (|> input
        (String->Vector '\n')
        (map (lambda row
               (map Char->Digit row))))))

(let PARSED (parse INPUT))

(let part1 (lambda input (do
  (let Matrix->Count (lambda sig matrix (|> matrix (map (lambda xs (> (count/int (- 1 (- 1 sig)) xs) (count/int (- 1 sig) xs)))) (map Bool->Int) (Bits->Integer))))
  (let matrix (transpose input))
  (let gamma (Matrix->Count 1 matrix))
  (let epsilon (Matrix->Count 0 matrix))
  (* gamma epsilon))))

  (let count-bit
  (lambda rows idx bit
    (count/int
      bit
      (map (lambda r (get idx r)) rows))))

(let find-rating
  (lambda rows prefer-most? (do
    (let width (length (get 0 rows)))

    (letrec step
      (lambda idx remaining
        (if (or (= (length remaining) 1) (= idx width))
            remaining
            (do
              (let ones  (count-bit remaining idx 1))
              (let zeros (count-bit remaining idx 0))

              (let keep-bit
                (if prefer-most?
                    ;; oxygen
                    (if (>= ones zeros) 1 0)
                    ;; CO2
                    (if (<= zeros ones) 0 1)))

              (step
                (+ idx 1)
                (filter (lambda r (= (get idx r) keep-bit)) remaining)
                )))))

    (get (step 0 rows)))))

(let part2
  (lambda input (do
    (let oxygen-bits (find-rating input true))
    (let co2-bits    (find-rating input false))
    (* (Bits->Integer oxygen-bits)
       (Bits->Integer co2-bits)))))


[(part1 PARSED) (part2 PARSED)]"#,
                "[198 230]",
            ),
            (
                r#"(let INPUT
"r, wr, b, g, bwu, rb, gb, br

brwrr
bggr
gbbr
rrbgbr
ubwu
bwurrg
brgr
bbrgwb")

(let parse (lambda input (do
    (let lines (|> input (String->Vector '\n')))
    {
      (|> lines (first) (String->Vector ',') (map (lambda xs (filter (lambda x (not (=# x ' '))) xs))))
      (|> lines (drop/first 2))
    })))

(let part1 (lambda { patterns-input towels } (do
  (let patterns (reduce (lambda a b (do (Set/add! b a) a)) [[] [] [] [] [] [] [] [] []] patterns-input))
  (letrec dp? (lambda str (loop/some-range? 1 (length str) (lambda i (do
    (let a (slice 0 i str))
    (let b (slice i (length str) str))
    (or (and (Set/has? a patterns) (Set/has? b patterns)) (and (dp? a) (dp? b))))))))

  (count dp? towels))))

[(part1 (parse INPUT))]"#,
                "[6]",
            ),
            (
                r#"
(let res (lambda x y
(resolve/option (lambda [ a b c ] (+ a b c)) -1 [
    (if (= y 0) {false 0} {true (/ (+ 1 2 x) y)})
    (true/option (* 4 5 x))
    (if (< x 0) {false 0} {true (sqrt x)})
  ])
))

[(res 234 25) (res -1 25) (res 234 0)]
"#,
                "[{ true 4704 } { false -1 } { false -1 }]",
            ),
            (
                r#"
(let INPUT "7,4,9,5,11,17,23,2,0,14,21,24,10,16,13,6,15,25,12,22,18,20,8,19,3,26,1

22 13 17 11  0
 8  2 23  4 24
21  9 14 16  7
 6 10  3 18  5
 1 12 20 15 19

 3 15  0  2 22
 9 18 13 17  5
19  8  7 25 23
20 11 10 24  4
14 21 16 12  6

14 21 17 24  4
10 16 15  9 19
18  8 23 26 20
22 11 13  6  5
 2  0 12  3  7")
; [Char] -> {[Int] * [[[Int]]]}
(let parse (lambda input (do
  (let lines (|> input (String->Vector '\n') (filter not-empty?)))
  (let numbers (|> (car lines) (String->Vector ',') (map String->Integer)))
  (let boards (|> (cdr lines) (map (lambda xs (|> xs (String->Vector ' ') (filter not-empty?) (map String->Integer)))) (partition 5)))
  { numbers boards })))
; [[T]] -> [[T]]
(let board-lines
  (lambda board
    (cons board (transpose board))))
; [Int] -> [[[Char]]] -> Bool
(let line-complete?
  (lambda line drawn
    (every? (lambda x (Set/has? (Integer->String x) drawn)) line)))
; [[[Int]]] -> [[[Char]]] -> Bool
(let board-wins?
  (lambda board drawn
    (|> (board-lines board)
        (some? (lambda line
          (line-complete? line drawn))))))
; [Int] -> [[[[Int]]]] -> {Int * [[[Int]]]}
(let first-winning-board
  (lambda numbers boards (do
    (let drawn (buckets 32))
    (letrec step!
      (lambda i result
        (if (or
              (not (= (fst result) -1))
              (= i (length numbers)))
            result
            (do
              (Set/add! (Integer->String (get i numbers)) drawn)
              (let winners
                (filter (lambda b (board-wins? b drawn)) boards))
              (step!
                (+ i 1)
                (if (empty? winners)
                    result
                    { i (get 0 winners) }))))))
    (step! 0 { -1 [] }))))
; [[Int]] -> [[[Char]]] -> Int -> Int
(let score
  (lambda board drawn last-number (do
    (let unmarked-sum
      (|> board
          (flat)
          (filter
            (lambda x
              (not (Set/has? (Integer->String x) drawn))))
          (sum)))
    (* unmarked-sum last-number))))
; {[Int] * [[[Int]]]} -> Int
(let part1
  (lambda { numbers boards } (do
    (let { i board } (first-winning-board numbers boards))
    (let drawn (Vector->Set (map Integer->String (slice 0 (+ i 1) numbers))))
    (score board drawn (get i numbers)))))
(part1 (parse INPUT))"#,
                "4512",
            ),
            (
                r#"
(let Point   (Id!))
(let Segment (Id!))
(let Key     (Id!))
(let None    (Id!))

; Int -> Int -> { Point * { Int * Int } }
(let make-point
  (lambda x y
    { Point { x y } }))
; Point -> Point -> { Segment * { Point * Point } }
(let make-segment
  (lambda p q
    { Segment { p q } }))

; Point -> { Key * [Char] }
(let Point->Key
  (lambda { Tag { x y } }
    (if (= Tag Point ) { Key (cons (Integer->String x) "," (Integer->String y)) } { None [] })))

; [Char] -> [Int]
(let Point->Coords (lambda p (|> p (String->Vector ',') (map String->Integer))))

; [Char] -> [Segment]
(let parse
  (lambda input
    (|> input
        (String->Vector '\n')
        (filter not-empty?)
        (map
          (lambda line (do
            (let parts (String->Vector ' ' line))
            (let a (Point->Coords (get 0 parts)))
            (let b (Point->Coords (get 2 parts)))
            (make-segment
              (make-point (get 0 a) (get 1 a))
              (make-point (get 0 b) (get 1 b)))))))))
; Int -> Int -> [Int]
(let range*
  (lambda a b
    (if (<= a b)
        (range a b)
        (reverse (range b a)))))
; Segment -> [Point]
(let Segment->Points
  (lambda { Tag { { _ { x1 y1 } } { _ { x2 y2 } } } }
    (cond
        ; vertical
        (= x1 x2)
        (map (lambda y (make-point x1 y))
             (range (min y1 y2) (max y1 y2)))

        ; horizontal
        (= y1 y2)
        (map (lambda x (make-point x y1))
             (range (min x1 x2) (max x1 x2)))

        ; diagonal (45°)
        (= (abs (- x1 x2)) (abs (- y1 y2)))
        (map (lambda { x y } (make-point x y))
             (zip { (range* x1 x2) (range* y1 y2) }))

        [])))
; [Segment] -> Int
(let solve
  (lambda segments
    (|> segments
        (map Segment->Points) ; [ [Point] ]
        (flat)                ; [Point]
        (map Point->Key)      ; [Key]
        (map snd)
        (Table/count)
        (Table/values)
        (count (lambda n (>= n 2))))))

; [Char]
(let INPUT "0,9 -> 5,9
8,0 -> 0,8
9,4 -> 3,4
2,2 -> 2,1
7,0 -> 7,4
6,4 -> 2,0
0,9 -> 2,9
3,4 -> 1,4
0,0 -> 8,8
5,5 -> 8,2")

(solve (parse INPUT))"#,
                "12",
            ),
            (
                r#"
(let unpack (lambda { _ { _ { _ { y x }}}} (+ y x)))
(let unnest (lambda [[a b c ] [_ d]] [ a b c d ]))
(let both (lambda { [ y x z ] { a b } } (if (or a b) (* (+ y x) z) z)))
{ (unnest [[ 1 2 3 ] [ 4 5 6 ]]) { (unpack { 1 { 2 { 3 { 4 5 }}}}) (both { [ 2 3 -1 ] { false true } }) } }"#,
                "{ [1 2 3 5] { 9 -5 } }",
            ),
            (
                r#"; [Char]
(let INPUT "3,4,3,1,2")
; [Char] -> [Int]
(let parse (lambda input (do
    (let timers (|> input (String->Vector ',') (map String->Integer)))
    (let counts (zeroes 9))
      (for (lambda t (set! t (+ 1 (get t counts)) counts)) timers)
      counts)))
; [Int] -> [Int] ; length 9
(let step (lambda [ c0 c1 c2 c3 c4 c5 c6 c7 c8 ] [ c1 c2 c3 c4 c5 c6 (+ c7 c0) c8 c0 ]))
; Int -> [Int] -> [Int]
(let simulate (lambda days state (do
    (letrec rec (lambda i acc
        (if (= i days)
            acc
            (rec (+ i 1) (step acc)))))
    (rec 0 state))))
; [Int] -> Int
(let part1 (lambda input (sum (simulate 80 input))))
; Int
(part1 (parse INPUT))"#,
                "5934",
            ),
            (
                r#"; [Char]
(let INPUT "\#1 @ 1,3: 4x4
#2 @ 3,1: 4x4
#3 @ 5,5: 2x2")
; "\#123" -> 123
(let parse-id
  (lambda s
    (String->Integer (drop/first 1 s))))
; "3,2" -> [3 2]
(let parse-coords
  (lambda s
    (map String->Integer (String->Vector ',' (drop/last 1 s)))))
; "5x4" -> [5 4]
(let parse-size
  (lambda s
    (map String->Integer (String->Vector 'x' s))))
; [Char] -> {Int * {Int * Int * Int * Int}}
(let parse-claim
  (lambda line
    (do
      (let parts (String->Vector ' ' line))
      (let id (parse-id (get 0 parts)))
      ; (let [ x y ] (parse-coords (get 2 parts)))
      ; (let [ w h ] (parse-size (get 3 parts)))
      (let coords (parse-coords (get 2 parts)))
      (let size (parse-size (get 3 parts)))

      (let x (get 0 coords))
      (let y (get 1 coords))
      (let w (get 0 size))
      (let h (get 1 size))

      { id { x { y { w h } } } })))
; {Int * {Int * Int * Int * Int}} -> [[Int]]
(let claim->points
  (lambda { _ { x { y { w h } } } }
    (flat
        (map (lambda i
            (map (lambda j [ i j ])
                (range y (- (+ y h) 1))))
            (range x (- (+ x w) 1))))))

; [Int Int] -> [Char]
(let point->key
  (lambda [ x y ]
    (cons (Integer->String x) "," (Integer->String y))))

; [Char] -> Int
(let part1
  (lambda input
    (do
      (let claims
        (|> input
            (String->Vector '\n')
            (filter not-empty?)
            (map parse-claim)))

      (|> claims
          (map claim->points)   ; [ [[x y]] ]
          (flat)                ; [[x y]]
          (map point->key)      ; [String]
          (Table/count)         ; { key -> Int }
          (Table/values)
          (count (lambda n (>= n 2)))))))

(part1 INPUT)"#,
                "4",
            ),
            (
                r#"[
(apply (comp
    (map (String->Vector '-'))
    (map (map String->Integer))
    flat
    sum) ["1-2" "3-4" "5-6"])
(|> ["1-2" "3-4" "5-6"]
    (map (String->Vector '-'))
    (map (map String->Integer))
    flat
    sum)]"#,
                "[21 21]",
            ),
            (
                r#"(let puncts ['!' ',' '.' '?' ' ' '\'' '\n'])
(let punct? (lambda x (some? (apply =# x) puncts)))

(let palindrome/raw? (lambda xs (match? xs (reverse xs))))
(let palindrome? (comp (map lower) (exclude punct?) palindrome/raw?))
(|> [
  "Was it a cat I saw?"
  "No lemon, no melon"
  "No one made killer apparel like Dame Noon."
  "Go hang a salami, I'm a lasagna hog"
  "Stab nail at ill, italian bats!"
]
(map palindrome?)
(every? identity))"#,
                "true",
            ),
            (
                r#"; SRM 727: Problem 1 - MakeTwoConsecutive
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let solve? (lambda s (and (> (length s) 2) (do
  (let n (length s))
  (integer c 0)
  (loop/range/exclusive i 0 (- n 1) (if (=# (get i s) (get (+ i 1) s)) (&alter! c (+ (&get c) 1))))
  (loop/range/exclusive j 0 (- n 2) (if (=# (get j s) (get (+ j 2) s)) (&alter! c (+ (&get c) 1))))
  (> (get c) 0)))))

[
  (solve? "BCAB")
  (solve? "BB")
  (solve? "A")
  (solve? "AABB")
  (solve? "BAB")
  (solve? "KEEP")
]"#,
                "[false false false true true true]",
            ),
            (
                r#"(let max-water (lambda input (do
  (letrec max-water-rec (lambda l r out
    (if (< l r)
      (do
        (let width (- r l))
        (let left (get l input))
        (let right (get r input))
        (let min-height (min left right))
        (let area (* width min-height))
        (let condition (< left right))
        (max-water-rec (if condition (+ l 1) l) (unless condition (- r 1) r) (max area out)))
     out)))
  (max-water-rec 0 (- (length input) 1) 0))))

(max-water [ 3 9 4 8 2 6 1 ])"#,
                "24",
            ),
            (
                r#"
(let fn (lambda { x y } (do
  (let vec [ 1 2 3 ])
  (let [ a b ] vec)
      [ a b  x y ]
  )))
(let { x { y z }} { 10 { [ 1 2 3 ] false} })
(let def { true { [ 1 2 3 4 5 ] (lambda [ a . b ] (+ (sum b) a)) } })
(let { a1 { b1 c1 } } def)
{ z  { (fn { 10 23 }) { a1 (c1 b1)} } }"#,
                "{ false { [1 2 10 23] { true 15 } } }",
            ),
            (r#"(let [ a b . rest ] [ 1 2 3 4 5 6 ])
{ a rest }"#, "{ 1 [3 4 5 6] }"),
            (
                r#"(let rev (lambda xs (do
  (letrec rec/rev (lambda xs out
                  (if (empty? xs) out
                      (rec/rev (cdr xs) (cons [(car xs)] out)))))
  (rec/rev xs []))))

(let xs [ 1 2 3 4 ])

[
 (rev xs)
 (rev xs)
 (rev xs)
 (rev xs)
]"#,
                "[[4 3 2 1] [4 3 2 1] [4 3 2 1] [4 3 2 1]]",
            ),

            (
                r#"
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let INPUT "2333133121414131402")
(let parse (comp (map Char->Digit)))
(let part1 (lambda input (do
  (integer file-id -1)
  (let disk (|> input (reduce/i (lambda disk ch i (cons disk
  (if (even? i) (do
    (&alter! file-id (+ (&get file-id) 1))
    (let id (get file-id))
    (Vector/new (lambda _ id) ch))
    (Vector/new (lambda _ -1) ch)))) [])))
  (let blanks (reduce/i (lambda a x i (do (if (= x -1) (push! i a)) a)) [] disk))
  (letrec fragment?! (lambda ind out (do
    (let i (get ind blanks))
    (if (= (last disk) -1) (do (pop! disk) (fragment?! ind out))
      (if (not (<= (length disk) i)) (do
        (set! i (last disk) disk)
        (pop! disk)
        (fragment?! (+ ind 1) out)
      ) false)))))
  (fragment?! 0 true)
  (|> disk (reduce/i (lambda a b i (+ a (* b i))) 0)))))
(part1 (parse INPUT))"#,
                "1928",
            ),

            (
                r#"(let parse (comp (String->Vector '\n') (map String->Integer)))
(let part1 (comp
  (map (lambda secret (do
    (integer SECRET secret)
    ; Each step of the above process involves mixing and pruning:

    ; To mix a value into the secret number,
    ; calculate the bitwise XOR of the given value and the secret number.
    ;  Then, the secret number becomes the result of that operation.
    ; (If the secret number is 42 and you were to mix 15 into the secret number,
    ; the secret number would become 37.)
    (let mix (lambda value (do (&alter! SECRET (^ value (get SECRET))) (get SECRET))))

    ; To prune the secret number,
    ; calculate the value of the secret number modulo 777216.
    ; Then, the secret number becomes the result of that operation.
    (let prune (lambda value (do (&alter! SECRET (emod value 777216)) (get SECRET))))

    (let random (lambda (|>
          (get SECRET)

          (fp/mul 64)        ; Calculate the result of multiplying the secret number by 64.

          mix        ; Then, mix this result into the secret number.
          prune       ; Finally, prune the secret number.

          (fp/div 32)        ; Calculate the result of dividing the secret number by 32.
                        ; Round the result down to the nearest integer.

         mix         ; Then, mix this result into the secret number.
         prune       ; Finally, prune the secret number.

          (fp/mul 2048)      ; Calculate the result of multiplying the secret number by 2048.

          mix         ; Then, mix this result into the secret number.
          prune       ; Finally, prune the secret number.
          )))

        ; In a single day, buyers each have time to generate 2000 new secret numbers
        (loop/repeat 2000 random)
        (get SECRET))))
    ; What is the sum of the 2000th secret number generated by each buyer?
    sum))
(part1 (parse "1
10
100
2024"))"#,
                "1234258",
            ),
            (
                r#"; solve :: [[Char]] -> Int
(let solve (comp
    (map (Vector/get-unsafe 1))
    (map (lambda x (if (=# x '-') -1 1)))
    sum))

(map solve [["--X" "X++" "X++"] ["++X" "++X" "X++"] ["X++" "++X" "--X" "X--"]])
; [ 1 3 0 ]
"#,
                "[1 3 0]",
            ),
            (
                r#"(let group-anagrams (comp
    (map (lambda w { w (sort ># w)}))
    (sort (lambda { _ a } { _ b } (String/gt? a b)))
    (reduce/i (lambda a b i (do
      (let { bw bs } b)
      (let prev (last a))
      (cond (empty? prev) (set! 0 [b] a)
            (not (match? (snd (last prev)) bs)) (push! [b] a)
            (push! b prev))
      a)) [[]])
      (map (cond (map fst)))))

(group-anagrams ["eat" "tea" "tan" "ate" "nat" "bat"])"#,
                "[[\"nat\" \"tan\"] [\"eat\" \"tea\" \"ate\"] [\"bat\"]]",
            ),

            (
                r#"(let binary-search (lambda arr target
  (do
    (let L (box 0))
    (let R (box (- (length arr) 1)))
    (let result (box -1)) ; Store index here, -1 if not found

    (while (and (<= (get 0 L) (get 0 R)) (= (get 0 result) -1))
        (do
          (let mid (/ (+ (get 0 L) (get 0 R)) 2))
          (let val (get mid arr))
          (cond
            (= val target) (set! 0 mid result)
            (< val target) (set! 0 (+ mid 1) L)
            (set! 0 (- mid 1) R))))
    (get 0 result))))

; Usage with your sorted result
(let sorted-vec [1 2 5 5 6 9])
(binary-search sorted-vec 6)"#,
                "4",
            ),

            (
                r#"
(let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))
(let correct (Vector->Set ["spelling" "bat" "cat"]))

(let generate-abc (lambda (do
  (let offset (Char->Int 'a'))
  (let out [])
  (loop/range/exclusive i 0 26 (push! (Int->Char (+ i offset)) out))
  out)))

(let abc (generate-abc))

(let autocorrect (lambda word (if (Set/has? word correct) word (do

    (let temp (copy word))
    (boolean loop? true)
    (integer i 0)
    (&mut out word)

    (while (and (true? loop?) (< (get i) (length word))) (do

        (let filtered (filter/i (lambda _ j (<> j (get i))) word))
        (if (Set/has? filtered correct) (do
            (&alter! out filtered)
            (&alter! loop? false)))

        (if (> (get i) 0) (do
          (let prev (get (- (get i) 1) temp))
          (let next (get (get i) temp))
          (set! (- (get i) 1) next temp)
          (set! (get i) prev temp)

          (if (Set/has? temp correct) (do
            (&alter! out temp)
            (&alter! loop? false))
            (do
              (set! (- (get i) 1) prev temp)
              (set! (get i) next temp)))))

        (integer k 0)
        (while (and (true? loop?) (< (get k) (length abc))) (do
          (let a (get (get k) abc))
          (let t (get (get i) temp))
          (set! (get i) a temp)
          (if (Set/has? temp correct) (do
              (&alter! out temp)
              (&alter! loop? false))
              (set! (get i) t temp))
          (&alter! k (+ (&get k) 1))))

        (integer j 0)
        (while (and (true? loop?) (< (get j) (length abc))) (do
          (let a (get (get j) abc))
          (let added (cons (slice 0 (get i) word) [a] (slice (get i) (length word) word)))
          (if (Set/has? added correct) (do
              (&alter! out added)
              (&alter! loop? false)))
          (&alter! j (+ (&get j) 1))))

        (&alter! i (+ (&get i) 1))))
    (&get out)))))
(every? (lambda x (Set/has? x correct)) [

  (autocorrect "spellling")
  (autocorrect "speling")
  (autocorrect "spelljng")
  (autocorrect "seplling")

            ])"#,
                "true",
            ),

            (
                r#"(let .env "PORT = 8080
DB   = postgres
SECRET = SANTA")

(let parse/env (comp
                (String->Vector '\n')
                (exclude empty?)
                (map (comp (String->Vector ' ')
                (map (comp (exclude (apply =# '='))))
                (exclude empty?)))))

(let ENV (reduce
  (lambda a [ k v ] (do (Table/set! k v a) a))
  (buckets 32)
  (parse/env .env)))

(let option (Table/get* "PORT" ENV))
(match option None "" (Some value) value)"#,
                "8080",
            ),

            (
                r#"
  (let ++ (lambda vrbl (&alter! vrbl (+ (&get vrbl) 1))))

    (let solve? (lambda s
  (and (> (length s) 2) (do
    (let n (length s))
    (integer c 0)
    (loop/range/exclusive i 0 (- n 1) (if (=# (get i s) (get (+ i 1) s)) (&alter! c (+ (&get c) 1))))
    (loop/range/exclusive j 0 (- n 2) (if (=# (get j s) (get (+ j 2) s)) (&alter! c (+ (&get c) 1))))
    (> (get c) 0)))))

(map solve? ["BCAB" "BB" "A" "AABB" "BAB" "KEEP"])"#,
                "[false false false true true true]",
            ),

            (
                r#"(let modulus 33554393)
(let multiplier 252533)
(let seed 20151125)

(let mod-add (lambda a b m (do
    (let s (+ a b))
    (if (>= s m) (- s m) s))))

(letrec mul-mod/loop (lambda a b m acc
    (if (= b 0)
        acc
        (mul-mod/loop
            (mod-add a a m)
            (/ b 2)
            m
            (if (= (% b 2) 1)
                (mod-add acc a m)
                acc)))))

(let mul-mod (lambda a b m (mul-mod/loop a b m 0)))

(letrec pow-mod/loop (lambda base exp m acc
    (if (= exp 0)
        acc
        (pow-mod/loop
            (mul-mod base base m)
            (/ exp 2)
            m
            (if (= (% exp 2) 1)
                (mul-mod acc base m)
                acc)))))

(let pow-mod (lambda base exp m (pow-mod/loop base exp m 1)))

(let code-index (lambda row col (do
    (let k (+ row col -2))
    (+ (/ (* k (+ k 1)) 2) col))))

(let code-at (lambda row col (do
    (let idx (code-index row col))
    (let factor (pow-mod multiplier (- idx 1) modulus))
    (mul-mod seed factor modulus))))

[(code-at 6 6) (code-at 2981 3075)]
"#,
                "[27995004 9132360]",
            ),

            (
                r#"(let h (lambda payload (do
(let [a b c] payload)
(letrec step (lambda i [i i i]))
(let final-state (step 1))
(do
(let [x y z] final-state)
(+ a b x)
))))
(h [1 2 3 4])"#,
                "4",
            ),

            (
                r#"(let secret "iwrupvqb")
(let secret-bytes [105 119 114 117 112 118 113 98])

(let K [
-680876936 -389564586 606105819 -1044525330
-176418897 1200080426 -1473231341 -45705983
1770035416 -1958414417 -42063 -1990404162
1804603682 -40341101 -1502002290 1236535329
-165796510 -1069501632 643717713 -373897302
-701558691 38016083 -660478335 -405537848
568446438 -1019803690 -187363961 1163531501
-1444681467 -51403784 1735328473 -1926607734
-378558 -2022574463 1839030562 -35309556
-1530992060 1272893353 -155497632 -1094730640
681279174 -358537222 -722521979 76029189
-640364487 -421815835 530742520 -995338651
-198630844 1126891415 -1416354905 -57434055
1700485571 -1894986606 -1051523 -2054922799
1873313359 -30611744 -1560198380 1309151649
-145523070 -1120210379 718787259 -343485551
])

(let left-rotate (lambda x c
(| (<< x c) (& (>> x (- 32 c)) (- (<< 1 c) 1)))))

(let add32 (lambda a b (do
(let s0 (+ (& a 255) (& b 255)))
(let r0 (& s0 255))
(let c0 (>> s0 8))

(let s1 (+ (& (>> a 8) 255) (& (>> b 8) 255) c0))
(let r1 (& s1 255))
(let c1 (>> s1 8))

(let s2 (+ (& (>> a 16) 255) (& (>> b 16) 255) c1))
(let r2 (& s2 255))
(let c2 (>> s2 8))

(let s3 (+ (& (>> a 24) 255) (& (>> b 24) 255) c2))
(let r3 (& s3 255))

(| r0 (| (<< r1 8) (| (<< r2 16) (<< r3 24)))))))

(let add32-4 (lambda a b c d
(add32 (add32 a b) (add32 c d))))

(let block [0])
(loop/range/exclusive i 1 64 (push! 0 block))
(let words [0])
(loop/range/exclusive j 1 16 (push! 0 words))

(let shift-by (lambda i
(do
(let r (% i 4))
(if (< i 16)
(if (= r 0) 7 (if (= r 1) 12 (if (= r 2) 17 22)))
(if (< i 32)
(if (= r 0) 5 (if (= r 1) 9 (if (= r 2) 14 20)))
(if (< i 48)
(if (= r 0) 4 (if (= r 1) 11 (if (= r 2) 16 23)))
(if (= r 0) 6 (if (= r 1) 10 (if (= r 2) 15 21)))))))))

(let md5-a0! (lambda n (do
(loop/range/exclusive bi 0 8 (set! bi (get bi secret-bytes) block))

(let div-init
(if (>= n 1000000000) 1000000000
(if (>= n 100000000) 100000000
(if (>= n 10000000) 10000000
(if (>= n 1000000) 1000000
(if (>= n 100000) 100000
(if (>= n 10000) 10000
(if (>= n 1000) 1000
(if (>= n 100) 100
(if (>= n 10) 10 1))))))))))
(integer div div-init)

(integer x n)
(integer msg-len 8)
(loop/range/exclusive di 0 10 (if (> (get div) 0) (do
(let digit (/ (get x) (get div)))
(set! (get msg-len) (+ 48 digit) block)
(&alter! x (% (get x) (get div)))
(&alter! div (/ (get div) 10))
(&alter! msg-len (+ (get msg-len) 1)))
nil))

(set! (get msg-len) 128 block)
(loop/range/exclusive zi 0 56 (if (> zi (get msg-len))
(set! zi 0 block)
nil))

(let bit-len (* (get msg-len) 8))
(set! 56 (& bit-len 255) block)
(set! 57 (& (>> bit-len 8) 255) block)
(set! 58 (& (>> bit-len 16) 255) block)
(set! 59 (& (>> bit-len 24) 255) block)
(set! 60 0 block)
(set! 61 0 block)
(set! 62 0 block)
(set! 63 0 block)

(loop/range/exclusive wi 0 16 (do
(let j (* wi 4))
(set! wi (| (get j block)
   (| (<< (get (+ j 1) block) 8)
      (| (<< (get (+ j 2) block) 16)
         (<< (get (+ j 3) block) 24)))) words)))

(let a0 1732584193)
(let b0 -271733879)
(let c0 -1732584194)
(let d0 271733878)

(integer A a0)
(integer B b0)
(integer C c0)
(integer D d0)
(integer f 0)
(integer g 0)

(loop/range/exclusive ri 0 64 (do
(if (< ri 16)
(do
  (&alter! f (| (& (get B) (get C)) (& (~ (get B)) (get D))))
  (&alter! g ri))
(if (< ri 32)
(do
  (&alter! f (| (& (get D) (get B)) (& (~ (get D)) (get C))))
  (&alter! g (% (+ (* 5 ri) 1) 16)))
(if (< ri 48)
(do
  (&alter! f (^ (get B) (^ (get C) (get D))))
  (&alter! g (% (+ (* 3 ri) 5) 16)))
(do
  (&alter! f (^ (get C) (| (get B) (~ (get D)))))
  (&alter! g (% (* 7 ri) 16))))))
(let x4 (add32-4 (get A) (get f) (get ri K) (get (get g) words)))
(let new-b (add32 (get B) (left-rotate x4 (shift-by ri))))
(let old-d (get D))
(&alter! D (get C))
(&alter! C (get B))
(&alter! B new-b)
(&alter! A old-d)))

(add32 a0 (get A)))))

(let has-five-leading-zeroes?! (lambda n (do
(let a (md5-a0! n))
(and (= (& a 255) 0)
 (= (& (>> a 8) 255) 0)
 (< (& (>> a 16) 255) 16)))))

(integer answer 0)
(loop/range/exclusive candidate 1 500001 (if (and (= (get answer) 0) (has-five-leading-zeroes?! candidate))
(&alter! answer candidate)
nil))
(get answer)
"#,
                "346386",
            ),


            (r#"(let input "123 -> x
456 -> y
x AND y -> d
x OR y -> e
x LSHIFT 2 -> f
y RSHIFT 2 -> g
NOT x -> h
NOT y -> i
d -> a")

(let mask16 (lambda (value) (% value 65536)))

(let parse-operand
  (lambda (token)
    (if (digit? (get 0 token))
      {true {(String->Integer token) ""}}
      {false {0 token}})))

(let parse-rule
  (lambda (words)
    (let dest (last words))
    (let empty (parse-operand "0"))
    (let expr
      (cond
        (= (length words) 3) {"SET" {(parse-operand (get 0 words)) {empty 0}}}
        (= (length words) 4) {"NOT" {(parse-operand (get 1 words)) {empty 0}}}
        (match? (get 1 words) "AND") {"AND" {(parse-operand (get 0 words)) {(parse-operand (get 2 words)) 0}}}
        (match? (get 1 words) "OR") {"OR" {(parse-operand (get 0 words)) {(parse-operand (get 2 words)) 0}}}
        (match? (get 1 words) "LSHIFT") {"LSHIFT" {(parse-operand (get 0 words)) {empty (String->Integer (get 2 words))}}}
        {"RSHIFT" {(parse-operand (get 0 words)) {empty (String->Integer (get 2 words))}}}))
    {dest expr}))

(let parse-input
  (lambda (text)
    (reduce
      (lambda (rules {left right})
        (Table/set! left right rules)
        rules)
      (Table/new/capacity 512)
      (map parse-rule (map split/words (split/lines text))))))

(letrec eval-wire!
  (lambda (rules wire cache)
    (if (Table/has? wire cache)
      (Table/get-unsafe wire cache)
      (block
        (let expr (Table/get-unsafe wire rules))
        (let {op data} expr)
        (let {left rest} data)
        (let {right shift} rest)
        (let eval-operand
          (lambda (operand)
            (if (fst operand)
              (fst (snd operand))
              (eval-wire! rules (snd (snd operand)) cache))))
        (let value
          (cond
            (match? op "SET") (eval-operand left)
            (match? op "NOT") (- 65535 (eval-operand left))
            (match? op "AND") (& (eval-operand left) (eval-operand right))
            (match? op "OR") (| (eval-operand left) (eval-operand right))
            (match? op "LSHIFT") (<< (eval-operand left) shift)
            (>> (eval-operand left) shift)))
        (let signal (mask16 value))
        (Table/set! wire signal cache)
        signal))))

(let part1
  (lambda (text)
    (let rules (parse-input text))
    (let cache (Table/new/capacity 512))
    (eval-wire! rules "a" cache)))


(let part2
  (lambda (text)
    (let modified (cons text ['\n'] "956 -> b"))
    (let rules (parse-input modified))
    (let cache (Table/new/capacity 512))
    (eval-wire! rules "a" cache)))
{(part1 input) (part2 input)}
"#, "{ 72 72 }"),

(r#"(let input "London to Dublin = 464
London to Belfast = 518
Dublin to Belfast = 141")
; (let input (read! "input.txt"))
(let parse (comp
          (split/lines)
          (map (split " = ")) (map (lambda ([a b])
            (let [l r] (split " to " a))
          {{l r} (String->Integer b)}))))

(let edge-key (lambda (a b) (join "|" [a b])))

(let entries (parse input))
(let locations
  (|> entries
    (map (lambda ({{l r}}) [l r]))
    flat
    Vector->Set
    Set->Vector))

(let distances
  (|> entries
    (map (lambda ({{l r} d})
        [
          { (edge-key l r) d }
          { (edge-key r l) d }
        ]))
    flat
    Vector->Table))

(let route-distance
  (lambda (route)
    (|> route
      (map/adjacent
        (lambda (a b) (Table/get-unsafe (edge-key a b) distances)))
      sum/int)))

(let route-distances
  (|> locations
    permutation
    (map route-distance)))

(let part1 (minimum route-distances))
(let part2 (maximum route-distances))

{
  part1
  part2
}"#, "{ 605 982 }"
),
(r#"(let input (string 34 97 122 108 103 120 100 98 108 106 119 121 103 121 116 116 122 107 102 119 117 120 118 34 10 34 118 92 120 102 98 92 34 108 103 115 92 34 107 118 106 102 121 119 109 117 116 92 120 57 99 114 34 10 34 92 92 122 114 115 92 92 115 121 117 114 34))

(letrec memory-length (lambda (line i total)
  (if (= i (- (length line) 1)) total
        (if (=# (get i line) '\\')
            (memory-length line (if (=# (get (+ i 1) line) 'x') (+ i 4) (+ i 2)) (+ total 1))
            (memory-length line (+ i 1) (+ total 1))))))

(let line-difference
  (lambda (line)
    (- (length line) (memory-length line 1 0))))

(|> input
  split/lines
  (map line-difference)
  sum)"#, "16"),

  (r#"(|> "

she sells
sea
shells by
the sea shore

"
  (trim)
  (split/lines)
  (map split/words)
  (flat)
  (map (lambda ([a . b]) (cons [(upper a)] b)))
  (join " 🐚 ")
)
"#, "She 🐚 Sells 🐚 Sea 🐚 Shells 🐚 By 🐚 The 🐚 Sea 🐚 Shore"),
(r#";    encode :: [[Char]] -> [{Int * [Char]}]
(let encode (lambda xs (do
  (mut prev (car xs))
  (mut counter 0)
  (let temp [])
  (let len (length xs))
  (loop/range/exclusive i 0 len
  (let x (get i xs))
  (if (=# x prev) (++ counter) (do (push! { counter prev } temp) (alter! prev x) (alter! counter 1))))
  (push! { counter prev } temp)
  temp)))
(encode ['a' 'a' 'a' 'a' 'b' 'c' 'c' 'a' 'a' 'd' 'e' 'e' 'e' 'e'])"#, "[{ 4 (char 97) } { 1 (char 98) } { 2 (char 99) } { 2 (char 97) } { 1 (char 100) } { 4 (char 101) }]"),
(r#"(let encode (lambda (xs) (do
  (mut prev (car xs))
  (mut counter 0)
  (let temp [])
  (let len (length xs))
  (loop/range/exclusive i 0 len
    (let x (get i xs))
    (if (=# x prev) (++ counter) (do (push! { counter prev } temp) (alter! prev x) (alter! counter 1))))
  (push! { counter prev } temp)
  (|> temp (map (lambda ({ a b }) (cons (Integer->String a) [b]))) (flat)))))

(&mut inp "1")
(loop/repeat 4 (lambda () (&alter! inp (encode (&get inp)))))
(&get inp)"#, "111221"),
(r#"(let Counter->Char (lambda (counter)
                              (cond
                                (= counter 1) '1'
                                (= counter 2) '2'
                                (= counter 3) '3'
                                (Int->Char (+ 48 counter)))))
  (let encode
    (lambda (xs)
      (let out [])
      (let len (length xs))
      (mut prev (get 0 xs))
      (mut counter 1)
      (mut i 1)
      (while (< i len)
        (let x (get i xs))
        (if (=# x prev)
          (++ counter)
          (do
            (push! (Counter->Char counter) out)
            (push! prev out)
            (alter! prev x)
            (alter! counter 1)))
        (alter! i (+ i 1)))
      (push! (Counter->Char counter) out)
      (push! prev out)
      out))

  (letrec repeat-encode
    (lambda (xs step)
      (if (= step 5)
        xs
        (repeat-encode (encode xs) (+ step 1)))))

  (length (repeat-encode "1" 0))
"#, "6"),
(r#"(let INPUT "seeds: 79 14 55 13

seed-to-soil map:
50 98 2
52 50 48

soil-to-fertilizer map:
0 15 37
37 52 2
39 0 15

fertilizer-to-water map:
49 53 8
0 11 42
42 0 7
57 7 4

water-to-light map:
88 18 7
18 25 70

light-to-temperature map:
45 77 23
81 45 19
68 64 13

temperature-to-humidity map:
0 69 1
1 0 69

humidity-to-location map:
60 56 37
56 93 4")

(let blocks (split ['\n' '\n'] INPUT))

(let parse-number
  (lambda (text) (BigInt/new text)))

(let big-min
  (lambda (a b)
    (if (BigInt/lt? a b) a b)))

(let big-max
  (lambda (a b)
    (if (BigInt/lt? a b) b a)))

(let parse-seeds
  (lambda (line)
    (let words (split/words line))
    (let out [])
    (loop/range/exclusive i 1 (length words)
      (push! (parse-number (get i words)) out))
    out))

(let parse-map
  (lambda (section)
    (let lines (split ['\n'] section))
    (let out [])
    (loop/range/exclusive i 1 (length lines)
      (let line (get i lines))
      (if (not-empty? line)
        (block
          (let [dst src len] (map parse-number (split/words line)))
          (push! [dst src len] out))))
    out))

(let seeds (parse-seeds (get 0 blocks)))

(let maps [])
(loop/range/exclusive block-index 1 (length blocks)
  (push! (parse-map (get block-index blocks)) maps))

(let apply-map-to-value
  (lambda (value rows)
    (let result [value])
    (mut found false)
    (let row-count (length rows))
    (loop i (and (< i row-count) (not found))
      (let [dst src len] (get i rows))
      (if (BigInt/lte? src value)
        (if (BigInt/lt? value (BigInt/add src len))
          (do
            (set! 0 (BigInt/add dst (BigInt/sub value src)) result)
            (alter! found true)))))
    (car result)))

(let seed-location
  (lambda (seed)
    (let value [seed])
    (loop/range/exclusive i 0 (length maps)
      (set! 0 (apply-map-to-value (get 0 value) (get i maps)) value))
    (car value)))

(let part1
  (block
    (let best [(BigInt/new "99999999999999999999")])
    (loop/range/exclusive i 0 (length seeds)
      (set! 0 (big-min (car best) (seed-location (get i seeds))) best))
    (car best)))

(let seed-ranges
  (block
    (let out [])
    (loop/range/exclusive/by i 0 (length seeds) 2
      (let start (get i seeds))
      (let len (get (+ i 1) seeds))
      (push! [start (BigInt/add start len)] out))
    out))

(let apply-row-to-ranges!
  (lambda (pending [ dst src len ] mapped)
    (let next [])
    (let src-end (BigInt/add src len))
    (loop/range/exclusive i 0 (length pending)
      (let [start end] (get i pending))
      (let overlap-start (big-max start src))
      (let overlap-end (big-min end src-end))
      (if (BigInt/lt? overlap-start overlap-end)
        (do
          (if (BigInt/lt? start overlap-start)
            (push! [start overlap-start] next))
          (push! [
              (BigInt/add dst (BigInt/sub overlap-start src))
              (BigInt/add dst (BigInt/sub overlap-end src))
            ] mapped)
          (if (BigInt/lt? overlap-end end)
            (push! [overlap-end end] next)))
        (push! [start end] next)))
    next))

(let apply-map-to-ranges
  (lambda (ranges rows)
    (let mapped [])
    (let pending [ranges])
    (loop/range/exclusive row-index 0 (length rows)
      (set! 0 (apply-row-to-ranges! (car pending) (get row-index rows) mapped) pending))
    (loop/range/exclusive i 0 (length (car pending))
      (push! (get 0 i pending) mapped))
    mapped))

(let final-ranges
  (block
    (let ranges [seed-ranges])
    (loop/range/exclusive i 0 (length maps)
      (set! 0 (apply-map-to-ranges (car ranges) (get i maps)) ranges))
    (car ranges)))

(let part2
  (block
    (let best [(BigInt/new "99999999999999999999")])
    (loop/range/exclusive i 0 (length final-ranges)
      (let start (get i 0 final-ranges))
      (set! 0 (big-min (car best) start) best))
    (car best)))

[
  (Digits->Chars (BigInt/digits part1))
  (Digits->Chars (BigInt/digits part2))
]"#, "[\"35\" \"46\"]"),
(r#"(let INPUT "\#1 @ 1,3: 4x4
#2 @ 3,1: 4x4
#3 @ 5,5: 2x2")
(let N 8)
(let parse (comp
                (split/lines)
                (map (comp (split/words)))
                (map (lambda ([ a _ c d ])
                  {
                    (String->Integer (cdr a)) ; id
                    (|> c (drop/last 1) (split/commas) (map String->Integer)) ; pos
                    (|> d (split "x") (map String->Integer)) ; dim
                  }))))
(let update! (lambda (x y m) (set! x y (+ (get x y m) 1) m)))
(let part1 (comp
              (reduce (lambda (a { id [ x y ] [ w h ] })
                (loop/range/exclusive iy y (+ y h)
                  (loop/range/exclusive ix x (+ w x)
                    (update! ix iy a))) a)
                (Matrix/new (lambda _ _ 0) N N))
              (flat)
            (count (gt/int? 1))))

(let part2 (lambda (input)
  (let out (Vector/new (lambda _ 0) (+ (fst (at -1 input)) 1)))

  (let claim! (lambda (x y id m)
      (let prev (get x y m))
      (if (not (zero? prev)) (do
        (set! id id out)
        (set! prev prev out)))
      (set! x y id m)))
              (|> input (reduce (lambda (a { id [ x y ] [ w h ] })
                (loop/range/exclusive iy y (+ y h)
                  (loop/range/exclusive ix x (+ w x)
                    (claim! ix iy id a))) a)
                (Matrix/new (lambda _ _ 0) N N)))
      (let ids (map (lambda ({ id }) id) input))
      (let idx (find (lambda (id) (zero? (get id out))) ids))
      (get idx ids)))
(let PARSED (parse INPUT))
[(part1 PARSED) (part2 PARSED)]"#, "[4 3]"),

(r#"; Validates if a single character matches 'i', 'o', or 'l'
(let forbidden?
  (lambda (c)
    (or (=# c 'i') (or (=# c 'o') (=# c 'l')))))

; Evaluates whether a vector contains an increasing straight of 3 characters
(letrec has-straight?
  (lambda (chs i len)
    (if (>= i (- len 2))
        false
        (block
          (let c1 (get i chs))
          (let c2 (get (+ i 1) chs))
          (let c3 (get (+ i 2) chs))
          ; Use character subtraction to find the relative character distance
          (let dist1 (-# c2 c1))
          (let dist2 (-# c3 c2))
          ; A distance of 1 character unit is exactly (-# 'b' 'a')
          (let unit-one (-# 'b' 'a'))
          (if (and (=# dist1 unit-one) (=# dist2 unit-one))
              true
              (has-straight? chs (+ i 1) len))))))

; Counts distinct, non-overlapping character pairs
(letrec count-pairs
  (lambda (chs i len last-pair-char found-count)
    (if (>= i (- len 1))
        found-count
        (block
          (let c1 (get i chs))
          (let c2 (get (+ i 1) chs))
          (if (and (=# c1 c2) (not (=# c1 last-pair-char)))
              (count-pairs chs (+ i 2) len c1 (+ found-count 1))
              (count-pairs chs (+ i 1) len last-pair-char found-count))))))

; Scans a vector for forbidden characters
(letrec has-forbidden?
  (lambda (chs i len)
    (if (>= i len)
        false
        (if (forbidden? (get i chs))
            true
            (has-forbidden? chs (+ i 1) len)))))

; Aggregates rule validation steps into a unified conditional gate
(let valid-password?
  (lambda (chs)
    (let len (length chs))
    ; Replaced leaky 'unless' with explicit value-matching 'if' branches
    (if (has-forbidden? chs 0 len)
        false
        (if (has-straight? chs 0 len)
            (>= (count-pairs chs 0 len ' ' 0) 2)
            false))))

; Increments a mutable character vector at index tracking z-wrapping behavior
(letrec increment-at!
  (lambda (idx chs)
    (let current (get idx chs))
    (if (=# current 'z')
        (do
          (set! idx 'a' chs)
          (increment-at! (- idx 1) chs))
        ; Correct use of character operator: adding character unit distance 1
        (set! idx (+# current (-# 'b' 'a')) chs))))

; Mutates a copy of the password using local mutators inside an optimization block
(let next-password!
  (lambda (current-chs)
    (let last-idx (- (length current-chs) 1))
    (increment-at! last-idx current-chs)
    (while (not (valid-password? current-chs))
      (increment-at! last-idx current-chs))
    current-chs))

(|> "vzbxkghb" (next-password!) (next-password!))"#, "vzcaabcc")
        ];
        let std_ast = crate::baked::load_ast();
        for (inp, out) in &test_cases {
            if let crate::parser::Expression::Apply(items) = &std_ast {
                match crate::parser::merge_std_and_program(&inp, items[1..].to_vec()) {
                    Ok(exprs) => {
                        match crate::infer::infer_with_builtins_typed(
                            &exprs,
                            crate::types::create_builtin_environment(crate::types::TypeEnv::new()),
                        )
                        .map(|(typ, _)| typ)
                        {
                            Ok(_) => {
                                match crate::wat::compile_program_to_wat(&exprs) {
                                    Ok(result) => {
                                        let run_result = run_external_wat(&result);
                                        match run_result {
                                            Ok(res) => {
                                                assert_eq!(format!("{}", res), *out, "Solution");
                                            }
                                            Err(e) => {
                                                println!("{:?}", inp);
                                                panic!(
                                                    "Failed tests because {}\nInput:\n{}",
                                                    e, inp
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        // to figure out which test failed due to run time Error!
                                        // println!("{:?}", inp);
                                        panic!("Failed tests because {}\nInput:\n{}", e, inp);
                                    }
                                }
                            }
                            Err(e) => {
                                // println!("{:?}", inp);
                                panic!("Failed tests because {}\nInput:\n{}", e, inp);
                            }
                        }
                    }
                    Err(e) => {
                        // println!("{:?}", inp);
                        panic!("Failed tests because {}\nInput:\n{}", e, inp);
                    }
                }
            }
        }
    }
}
