// Summaries for producers and consumers that are not single-element maps.
// Match complete traversals: a correct-looking append alone is insufficient.
use super::*;

#[derive(Clone)]
pub(super) enum Source {
    Range {
        decimal: bool,
    },
    Exclusive,
    Span {
        params: Vec<Expression>,
        offset: Expression,
        count: Expression,
    },
    Window {
        slice: String,
    },
    Zip,
}

fn distinct(names: &[&str]) -> bool {
    names
        .iter()
        .enumerate()
        .all(|(i, n)| !names[..i].contains(n))
}

fn binding<'a>(form: &'a Expression, op: &str) -> Option<(&'a str, &'a Expression)> {
    let [Word(name), rhs] = call(form, op)? else {
        return None;
    };
    Some((name, rhs))
}

fn vector(expr: &Expression) -> bool {
    matches!(call(expr, "vector"), Some([]))
}

fn steps(body: &Expression) -> Option<&[Expression]> {
    let mut items = call(body, "do")?;
    while let [rest @ .., last] = items {
        if !is(last, "nil") {
            break;
        }
        items = rest;
    }
    Some(items)
}

// Return the index, bound and all operations before the unit increment.
fn scan<'a>(
    counter: &'a Expression,
    traversal: &'a Expression,
) -> Option<(&'a str, &'a Expression, &'a [Expression])> {
    let (i, Int(0)) = binding(counter, "mut")? else {
        return None;
    };
    let [test, body] = call(traversal, "while")? else {
        return None;
    };
    let [idx, limit] = call(test, "<")? else {
        return None;
    };
    let [actions @ .., step] = steps(body)? else {
        return None;
    };
    (is(idx, i) && increments(step, i)).then_some((i, limit, actions))
}

fn zero_length(test: &Expression, xs: &str) -> bool {
    matches!(call(test,"="),Some([len,Int(0)]) if length(len,xs))
}

impl Catalog {
    pub(super) fn empty_test(&self, test: &Expression, xs: &str) -> bool {
        zero_length(test, xs)
            || matches!(test,Apply(items) if matches!(&items[..],
            [Word(f),arg] if is(arg,xs) && matches!(self.rules.get(f),Some(Rule::Empty))))
    }

    pub(super) fn traversal(&self, params: &[Expression], body: &Expression) -> Option<Rule> {
        match params {
            [Word(xs)] if zero_length(body, xs) => Some(Rule::Empty),
            [Word(xs)] => pairs(xs, body).or_else(|| self.flatten(xs, body)),
            [Word(f), Word(xs)] => self
                .composition(f, xs, body)
                .or_else(|| self.range(f, xs, body).map(Rule::Source))
                .or_else(|| self.window(f, xs, body).map(Rule::Source))
                .or_else(|| self.span(params, xs, body).map(Rule::Source)),
            [_, _, Word(xs)] => self.span(params, xs, body).map(Rule::Source),
            [Word(f), Word(stop), Word(seed), Word(xs)] => until(f, stop, seed, xs, body),
            _ => None,
        }
    }

    fn composition(&self, f: &str, xs: &str, body: &Expression) -> Option<Rule> {
        let Apply(items) = body else { return None };
        match &items[..] {
            [Word(outer), Apply(inner)] => {
                let [Word(g), func, input] = &inner[..] else {
                    return None;
                };
                if !is(input, xs) || !is(func, f) {
                    return None;
                }
                match self.rules.get(g)? {
                    Rule::Filter {
                        indexed: false,
                        inverted: false,
                    } if outer == "length" => Some(Rule::Count),
                    Rule::Map { indexed: false }
                        if matches!(self.rules.get(outer), Some(Rule::Flat)) =>
                    {
                        Some(Rule::FlatMap)
                    }
                    _ => None,
                }
            }
            [Word(filter), callback, input]
                if is(input, xs)
                    && matches!(
                        self.rules.get(filter),
                        Some(Rule::Filter {
                            indexed: false,
                            inverted: false
                        })
                    ) =>
            {
                let [Word(x), neg] = call(callback, "lambda")? else {
                    return None;
                };
                let [pred] = call(neg, "not")? else {
                    return None;
                };
                (x != f && matches!(call(pred,f),Some([arg]) if is(arg,x))).then_some(
                    Rule::Filter {
                        indexed: false,
                        inverted: true,
                    },
                )
            }
            _ => None,
        }
    }

    fn range(&self, start: &str, end: &str, body: &Expression) -> Option<Source> {
        let [test, empty, other] = call(body, "if")? else {
            return None;
        };
        if !vector(empty) {
            return None;
        }
        if matches!(call(test,">="),Some([a,b]) if is(a,start)&&is(b,end)) {
            let Apply(args) = other else { return None };
            let [Word(f), a, b] = &args[..] else {
                return None;
            };
            return (matches!(
                self.rules.get(f),
                Some(Rule::Source(Source::Range { decimal: false }))
            ) && is(a, start)
                && matches!(call(b,"-"),Some([v,Int(1)]) if is(v,end)))
            .then_some(Source::Exclusive);
        }
        let [init, counter, traversal, result] = call(other, "do")? else {
            return None;
        };
        let (out, vec) = binding(init, "let")?;
        let [first] = call(vec, "vector")? else {
            return None;
        };
        let (i, seed) = binding(counter, "mut")?;
        let [guard, step] = call(traversal, "while")? else {
            return None;
        };
        let [inc, push] = steps(step)? else {
            return None;
        };
        if !distinct(&[i, out, start, end])
            || !is(result, out)
            || !is(seed, start)
            || !increments(inc, i)
            || !matches!(call(test,">"),Some([a,b]) if is(a,start)&&is(b,end))
            || !matches!(call(guard,"<"),Some([a,b]) if is(a,i)&&is(b,end))
        {
            return None;
        }
        let next = append(push, out)?;
        let cast = |e, n: &str| matches!(call(e,"Int->Dec"),Some([v]) if is(v,n));
        if is(first, start) && is(next, i) {
            Some(Source::Range { decimal: false })
        } else if cast(first, start) && cast(next, i) {
            Some(Source::Range { decimal: true })
        } else {
            None
        }
    }

    fn flatten(&self, xs: &str, body: &Expression) -> Option<Rule> {
        let [test, empty, rest] = call(body, "if")? else {
            return None;
        };
        let [single, row, other] = call(rest, "if")? else {
            return None;
        };
        if !self.empty_test(test, xs)
            || !vector(empty)
            || !matches!(call(single,"="),Some([n,Int(1)]) if length(n,xs))
            || !matches!(call(row,"get"),Some([v,Int(0)]) if is(v,xs))
        {
            return None;
        }
        let [init, size, counter, outer, result] = call(other, "do")? else {
            return None;
        };
        let (out, vec) = binding(init, "let")?;
        let (n, len) = binding(size, "let")?;
        let (i, bound, [item, width, inner_counter, inner]) = scan(counter, outer)? else {
            return None;
        };
        let (x, value) = binding(item, "let")?;
        let (m, cols) = binding(width, "let")?;
        let (j, limit, [push]) = scan(inner_counter, inner)? else {
            return None;
        };
        (distinct(&[xs, out, n, i, x, m, j])
            && vector(vec)
            && is(result, out)
            && length(len, xs)
            && is(bound, n)
            && element(value, xs, i)
            && length(cols, x)
            && is(limit, m)
            && element(append(push, out)?, x, j))
        .then_some(Rule::Flat)
    }

    fn window(&self, size: &str, xs: &str, body: &Expression) -> Option<Source> {
        let [test, empty, rest] = call(body, "if")? else {
            return None;
        };
        let [same, one, other] = call(rest, "if")? else {
            return None;
        };
        if !self.empty_test(test, xs)
            || !vector(empty)
            || !matches!(call(same,"="),Some([s,n]) if is(s,size)&&length(n,xs))
            || !matches!(call(one,"vector"),Some([v]) if is(v,xs))
        {
            return None;
        }
        let [init, width, counter, traversal, result] = call(other, "do")? else {
            return None;
        };
        let (out, vec) = binding(init, "let")?;
        let (n, len) = binding(width, "let")?;
        let (i, bound, [action]) = scan(counter, traversal)? else {
            return None;
        };
        let [guard, push, no] = call(action, "if")? else {
            return None;
        };
        let [end, max] = call(guard, "<=")? else {
            return None;
        };
        let Apply(args) = append(push, out)? else {
            return None;
        };
        let [Word(slice), from, to, input] = &args[..] else {
            return None;
        };
        let Some(Rule::Source(Source::Span {
            params,
            offset,
            count,
        })) = self.rules.get(slice)
        else {
            return None;
        };
        let [Word(a), Word(b), _] = params.as_slice() else {
            return None;
        };
        let next = |e| matches!(call(e,"+"),Some([x,s]) if is(x,i)&&is(s,size));
        (distinct(&[size, xs, out, n, i])
            && vector(vec)
            && is(result, out)
            && length(len, xs)
            && is(bound, n)
            && is(no, "nil")
            && next(end)
            && is(max, n)
            && is(from, i)
            && next(to)
            && is(input, xs)
            && is(offset, a)
            && matches!(call(count,"-"),Some([right,left]) if is(right,b)&&is(left,a)))
        .then(|| Source::Window {
            slice: slice.clone(),
        })
    }

    // Derive the start and number of elements from the actual index expression
    // and loop bound. Only local aliases of pure length/subtraction are folded.
    fn span(&self, params: &[Expression], xs: &str, body: &Expression) -> Option<Source> {
        let [test, empty, other] = call(body, "if")? else {
            return None;
        };
        if !self.empty_test(test, xs) || !is(empty, xs) {
            return None;
        }
        let [prefix @ .., counter, traversal, Word(out)] = call(other, "do")? else {
            return None;
        };
        let (i, limit, [push]) = scan(counter, traversal)? else {
            return None;
        };
        let [input, pos] = call(append(push, out)?, "get")? else {
            return None;
        };
        if !is(input, xs) || i == out || params.iter().any(|p| is(p, i) || is(p, out)) {
            return None;
        }
        let mut bounds = HashMap::new();
        for param in params {
            let Word(name) = param else { return None };
            if name != xs {
                bounds.insert(name.as_str(), param.clone());
            }
        }
        let mut initialized = false;
        for form in prefix {
            let (name, rhs) = binding(form, "let")?;
            if name == out && vector(rhs) && !initialized {
                initialized = true;
                continue;
            }
            if name == i || name == xs || name == out || bounds.contains_key(name) {
                return None;
            }
            let value = if length(rhs, xs) {
                rhs.clone()
            } else {
                let [left, Word(right)] = call(rhs, "-")? else {
                    return None;
                };
                let lhs = if length(left, xs) {
                    left.clone()
                } else {
                    let Word(k) = left else { return None };
                    bounds.get(k.as_str())?.clone()
                };
                // Keep the normal form bounded and avoid duplicating calculations.
                if call(&lhs, "-").is_some() {
                    return None;
                }
                let rhs = bounds.get(right.as_str())?;
                if !matches!(rhs, Word(_)) {
                    return None;
                }
                Apply(vec![Word("-".into()), lhs, rhs.clone()])
            };
            bounds.insert(name, value);
        }
        if !initialized {
            return None;
        }
        let Word(limit) = limit else { return None };
        let count = bounds.get(limit.as_str())?.clone();
        let offset = if is(pos, i) {
            Int(0)
        } else {
            let [Word(start), idx] = call(pos, "+")? else {
                return None;
            };
            if !is(idx, i) {
                return None;
            }
            bounds.get(start.as_str())?.clone()
        };
        Some(Source::Span {
            params: params.to_vec(),
            offset,
            count,
        })
    }

    pub(in crate::op) fn source(&self, base: Expression) -> FuseSource {
        self.producer(&base).unwrap_or(FuseSource::Vector(base))
    }

    fn producer(&self, base: &Expression) -> Option<FuseSource> {
        let Apply(items) = base else { return None };
        let [Word(name), args @ ..] = items.as_slice() else {
            return None;
        };
        let Rule::Source(source) = self.rules.get(name)? else {
            return None;
        };
        Some(match (source, args) {
            (Source::Range { .. } | Source::Exclusive, [start, end]) => FuseSource::Range {
                start: start.clone(),
                end: end.clone(),
                decimal: matches!(source, Source::Range { decimal: true }),
                exclusive: matches!(source, Source::Exclusive),
            },
            (
                Source::Span {
                    params,
                    offset,
                    count,
                },
                args,
            ) if args.len() == params.len() => FuseSource::Slice {
                params: params.clone(),
                args: args.to_vec(),
                offset: offset.clone(),
                count: count.clone(),
            },
            (Source::Window { slice }, [size, xs]) => FuseSource::Window {
                slice: slice.clone(),
                size: size.clone(),
                xs: xs.clone(),
            },
            (Source::Zip, [pair]) => {
                let (left, right) = parse_zip_pair_expr(pair)?;
                FuseSource::Zip { left, right }
            }
            _ => return None,
        })
    }
}

fn pairs(xs: &str, body: &Expression) -> Option<Rule> {
    let [first, second, third, fourth, traversal, result] = call(body, "do")? else {
        return None;
    };
    let (a, left) = binding(first, "let")?;
    let (b, right) = binding(second, "let")?;
    if vector(left) && vector(right) {
        let (n, len) = binding(third, "let")?;
        let (i, limit, [row, one, two]) = scan(fourth, traversal)? else {
            return None;
        };
        let (pair, value) = binding(row, "let")?;
        let projection = |action, dst, op| {
            matches!(call(append(action,dst)?,op),Some([x]) if is(x,pair)).then_some(())
        };
        if !distinct(&[xs, a, b, n, i, pair])
            || !length(len, xs)
            || !is(limit, n)
            || !element(value, xs, i)
            || !matches!(call(result,"tuple"),Some([x,y]) if is(x,a)&&is(y,b))
        {
            return None;
        }
        projection(one, a, "fst")?;
        projection(two, b, "snd")?;
        return Some(Rule::Unzip);
    }
    let (out, vec) = binding(fourth, "let")?;
    let (i, limit, [push]) = scan(third, traversal)? else {
        return None;
    };
    let [x, y] = call(append(push, out)?, "tuple")? else {
        return None;
    };
    (distinct(&[xs, a, b, i, out])
        && matches!(call(left,"fst"),Some([v]) if is(v,xs))
        && matches!(call(right,"snd"),Some([v]) if is(v,xs))
        && vector(vec)
        && is(result, out)
        && length(limit, a)
        && element(x, a, i)
        && element(y, b, i))
    .then_some(Rule::Source(Source::Zip))
}

fn until(f: &str, stop: &str, seed: &str, xs: &str, body: &Expression) -> Option<Rule> {
    let [init, flag, counter, size, traversal, result] = call(body, "do")? else {
        return None;
    };
    let (out, initial) = binding(init, "mut")?;
    let (done, off) = binding(flag, "mut")?;
    let (i, Int(0)) = binding(counter, "mut")? else {
        return None;
    };
    let (n, len) = binding(size, "let")?;
    let [cond, body] = call(traversal, "while")? else {
        return None;
    };
    let [running, bound] = call(cond, "and")? else {
        return None;
    };
    let [prefix @ .., item, acc, branch, inc] = steps(body)? else {
        return None;
    };
    let (x, value) = binding(item, "let")?;
    let (a, current) = binding(acc, "let")?;
    let names = [f, stop, seed, xs, out, done, i, n, x, a];
    let idx = match prefix {
        [] => i,
        [alias] => {
            let (idx, v) = binding(alias, "let")?;
            if names.contains(&idx) || !is(v, i) {
                return None;
            }
            idx
        }
        _ => return None,
    };
    let [test, yes, no] = call(branch, "if")? else {
        return None;
    };
    let (target, on) = binding(yes, "alter!")?;
    let (dst, next) = binding(no, "alter!")?;
    let indexed = |expr, op| {
        let [lhs, rhs, rest @ ..] = call(expr, op)? else {
            return None;
        };
        if !is(lhs, a) || !is(rhs, x) {
            return None;
        }
        index_arg(rest, idx)
    };
    let with_index = indexed(test, stop)?;
    (distinct(&names)
        && is(initial, seed)
        && is(off, "false")
        && length(len, xs)
        && is(result, out)
        && matches!(call(running,"not"),Some([v]) if is(v,done))
        && matches!(call(bound,"<"),Some([v,w]) if is(v,i)&&is(w,n))
        && element(value, xs, idx)
        && is(current, out)
        && increments(inc, i)
        && target == done
        && is(on, "true")
        && dst == out
        && indexed(next, f)? == with_index)
        .then_some(Rule::Until {
            indexed: with_index,
        })
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;

    #[test]
    fn renamed_traversals_lower_without_library_names() {
        // Rename the definitions and all their references after macro expansion.
        // This also checks that wrappers resolve their actual dependencies.
        let cases = [
            ("map/i", "(map/i + [1 2 3])"),
            ("filter/i", "(filter/i (lambda (x i) (> x i)) [1 2 3])"),
            ("reduce/i", "(reduce/i (lambda (a x i) (+ a x i)) 0 [1 2])"),
            ("some/i?", "(some/i? (lambda (x i) (= x i)) [1 2])"),
            ("every/i?", "(every/i? (lambda (x i) (> x i)) [1 2])"),
            ("count", "(count even? [2 4])"),
            ("exclude", "(sum (exclude even? [1 2 3]))"),
            (
                "reduce/until",
                "(reduce/until + (lambda (a x) (> x 3)) 0 [1 4])",
            ),
            (
                "reduce/until/i",
                "(reduce/until/i (lambda (a x i) (+ a x)) (lambda (a x i) (> i 2)) 0 [1 2])",
            ),
            ("flat", "(sum (flat [[1] [2]]))"),
            ("flat-map", "(sum (flat-map (lambda (x) [x x]) [1 2]))"),
            ("range", "(sum (range 1 4))"),
            ("range/int", "(sum (range/int 1 4))"),
            ("range/dec", "(sum/dec (range/dec 1 4))"),
            ("range/exclusive", "(sum (range/exclusive 1 4))"),
            ("slice", "(sum (slice 1 3 [1 2 3]))"),
            ("window", "(sum (map length (window 2 [1 2 3])))"),
            ("take/first", "(sum (take/first 2 [1 2 3]))"),
            ("take/last", "(sum (take/last 2 [1 2 3]))"),
            ("drop/first", "(sum (drop/first 2 [1 2 3]))"),
            ("drop/last", "(sum (drop/last 2 [1 2 3]))"),
            (
                "zip",
                "(map (lambda (p) (+ (fst p) (snd p))) (zip {[1 2] [3 4]}))",
            ),
            (
                "unzip",
                "(unzip (filter (lambda (p) (> (fst p) 0)) [{1 2} {0 3}]))",
            ),
        ];
        let rename = |name: &str| format!("renamed-{name}");
        fn rename_words(expr: &mut Expression, names: &HashMap<&str, String>) {
            match expr {
                Word(w) => {
                    if let Some(new) = names.get(w.as_str()) {
                        *w = new.clone()
                    }
                }
                Apply(items) => {
                    for item in items {
                        rename_words(item, names)
                    }
                }
                _ => {}
            }
        }
        let names = cases
            .iter()
            .map(|(name, _)| (*name, rename(name)))
            .chain([
                ("empty?", rename("empty?")),
                ("filter", rename("filter")),
                ("map", rename("map")),
            ])
            .collect();
        let Apply(std) = crate::baked::load_ast() else {
            unreachable!()
        };
        for (name, source) in cases {
            let program = crate::parser::merge_std_and_program(source, std[1..].to_vec()).unwrap();
            let mut root = lower_data_last_core_expression(&program);
            rename_words(&mut root, &names);
            let mut state = FuseNameState {
                catalog: Catalog::discover(&root, false),
                ..Default::default()
            };
            let expr = call(&root, "do").unwrap().last().unwrap();
            assert!(contains_word(expr, &rename(name)), "{source}");
            let fused = fuse_map_filter_reduce_chains_expr(expr, None, &mut state);
            assert!(
                !contains_word(&fused, &rename(name)) && fused.to_lisp().contains("(while "),
                "{name}: {}",
                fused.to_lisp()
            );
        }
    }
}
