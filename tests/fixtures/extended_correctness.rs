// Larger end-to-end puzzle programs, run with the extended test tier.
const EXTENDED_CORRECTNESS_CASES: &[(&str, &str)] = &[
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

(|> "vzbxkghb" (next-password!) (next-password!))"#, "vzcaabcc"),
];
