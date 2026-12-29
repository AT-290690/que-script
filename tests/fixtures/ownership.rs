// Reduced programs from the ownership audit, shared by Wasm and direct C tests.
pub const OWNERSHIP_CASES: &[(&str, &str, &str)] = &[
    (
        "alias-clear",
        "(let f (lambda (q)
           (let r q)
           (let x (get 0 q))
           (empty! r)
           [x]))
         (f [[1]])",
        "[[1]]",
    ),
    (
        "alias-replacement",
        "(let swap! (lambda (q)
           (let r q)
           (let x (get 0 q))
           (set! 0 (get 1 q) r)
           (set! 1 x r)))
         (let q [[1] [2]])
         (swap! q)
         q",
        "[[2] [1]]",
    ),
    (
        "escape-nested",
        "(let id (lambda (x) x))
         (let f (lambda () (let a [[[41]]]) (id (get 0 (get 0 a)))))
         (let v (f))
         (push! 2 v)
         v",
        "[41 2]",
    ),
    (
        "factory-map-nullary",
        "(let make (lambda (n) (lambda () n)))
         (let fs (map make [7]))
         (let f (get 0 fs))
         (f)",
        "7",
    ),
    (
        "capture-nullary-vector",
        "(let make (lambda (x) (lambda () x)))
         (let f (make [7]))
         (let x [3])
         {(f) x}",
        "{ [7] [3] }",
    ),
    (
        "capture-unary-collision",
        "(let make (lambda (n) (let x [n]) (lambda (i) x)))
         (let f (make 7))
         (let x (f 1))
         (push! 3 x)
         (f 1)",
        "[7 3]",
    ),
    (
        "queue",
        "(let q (Que/new))
         (Que/append! [7] q)
         (Que/first q)",
        "[7]",
    ),
    (
        "factory-layout-1",
        "(sig fresh (() -> [[T]]))
         (let fresh (lambda () [[] []]))
         (let put! (lambda (x q) (let v (get 1 q)) (set! (length v) x v)))
         (let q (fresh))
         (put! [7] q)
         (get 0 (get 1 q))",
        "[7]",
    ),
    (
        "local",
        "(let run (lambda (n) (let f (lambda () n)) (empty! [1]) (f)))
         (run 7)",
        "7",
    ),
    (
        "nested-map",
        "(map (lambda (x) (map (lambda (y) x) [1])) [2])",
        "[[2]]",
    ),
    (
        "nested-map-global",
        "(let xs [1 2])
         (map (lambda (x) (map (lambda (y) (+ x y)) xs)) xs)",
        "[[2 3] [3 4]]",
    ),
    (
        "conditional-alias",
        "(let wipe! (lambda (xs) (empty! xs)))
         (let run (lambda (flag q)
           (let r (if flag q [[2]]))
           (let old (get 0 q))
           (wipe! r)
           [old]))
         (run true [[1]])",
        "[[1]]",
    ),
];
