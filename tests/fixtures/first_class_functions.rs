// Each case uses top-level bindings deliberately. Wrapping them in another
// lambda would skip the distinction between value getters and function tags.
pub const FIRST_CLASS_FUNCTIONS: &[(&str, &str, &str)] = &[
    (
        "captured-vector",
        "(let make (lambda (n) (let xs [n]) (lambda () xs)))
         (let f (make 42))
         (f)",
        "[42]",
    ),
    (
        "forwarded-factory",
        "(let make (lambda () [1]))
         (let forward (lambda (f) f))
         (let create (forward make))
         (let a (create))
         (let b (create))
         (push! 2 a)
         {a b}",
        "{ [1 2] [1] }",
    ),
    (
        "captured-scalar",
        "(let make (lambda (n) (lambda () n))) (let f (make 42)) (f)",
        "42",
    ),
    (
        "capture-free",
        "(let make (lambda (n) (lambda () [7]))) (let f (make 42)) (f)",
        "[7]",
    ),
    (
        "function-alias",
        "(let fresh (lambda () [3]))
         (let alias fresh)
         (let f alias)
         (let a (f))
         (push! 4 a)
         {a (f)}",
        "{ [3 4] [3] }",
    ),
    (
        "callback",
        "(let invoke (lambda (f) (f))) (let fresh (lambda () [4])) (invoke fresh)",
        "[4]",
    ),
    (
        "aliased-environment",
        "(let make (lambda (n) (let xs [n]) (lambda () xs)))
         (let f (make 10))
         (let g f)
         (let a (g))
         (push! 5 a)
         (f)",
        "[10 5]",
    ),
    (
        "nullary-returning-nullary",
        "(let make (lambda () (lambda () [7]))) (let f (make)) (f)",
        "[7]",
    ),
    (
        "captured-callback",
        "(let wrap (lambda (f) (lambda () (f))))
         (let fresh (lambda () [7]))
         (let g (wrap fresh))
         (g)",
        "[7]",
    ),
    (
        "escaping-local-result",
        "(let make (lambda (n) (let xs [n]) (lambda () xs)))
         (let use (lambda (x) (let f (make x)) (f)))
         (use 42)",
        "[42]",
    ),
    (
        "escaping-unary-result",
        "(let make (lambda (n) (let xs [n]) (lambda (i) xs)))
         (let use (lambda (x) (let f (make x)) (f 0)))
         (use 42)",
        "[42]",
    ),
    (
        "forwarded-closure",
        "(let make (lambda (n) (let xs [n]) (lambda () xs)))
         (let forward (lambda (f) f))
         (let f (forward (make 4)))
         (f)",
        "[4]",
    ),
    (
        "unary-capture",
        "(let make (lambda (n) (let xs [n]) (lambda (i) (get i xs))))
         (let f (make 42))
         (f 0)",
        "42",
    ),
    (
        "unary-forward",
        "(let fresh (lambda (n) [n]))
         (let forward (lambda (f) f))
         (let f (forward fresh))
         (let a (f 1))
         (push! 2 a)
         {a (f 3)}",
        "{ [1 2] [3] }",
    ),
];
