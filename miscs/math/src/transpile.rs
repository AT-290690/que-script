use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Int(String),
    Dec(String),
    Ident(String),
    Op(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
}

#[derive(Debug, Clone)]
pub struct TranspileResult {
    pub que_source: String,
    pub line_map: Vec<LineMap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Blank,
    Assignment,
    Result,
}

#[derive(Debug, Clone)]
pub struct LineMap {
    pub owl_line: u32,
    pub que_line: u32,
    pub kind: LineKind,
    /// Column shift when mapping Que positions back to Owlgebra (Owl col = Que col + shift).
    pub col_shift: i32,
}

#[derive(Debug, Clone)]
pub struct TranspileError {
    pub message: String,
    pub line: u32,
    pub column: u32,
}

impl std::fmt::Display for TranspileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "line {} column {}: {}",
            self.line + 1,
            self.column + 1,
            self.message
        )
    }
}

pub fn transpile_owlgebra_to_que(source: &str) -> Result<TranspileResult, TranspileError> {
    let mut que_lines = Vec::new();
    let mut line_map = Vec::new();
    let mut que_line = 0u32;

    let raw_lines: Vec<&str> = source.lines().collect();
    let mut meaningful = Vec::new();
    for (idx, line) in raw_lines.iter().enumerate() {
        let stripped = strip_line_comment(line);
        if stripped.trim().is_empty() {
            continue;
        }
        meaningful.push((idx as u32, stripped));
    }

    if meaningful.is_empty() {
        return Ok(TranspileResult {
            que_source: String::new(),
            line_map,
        });
    }

    for (pos, (owl_line, line)) in meaningful.iter().enumerate() {
        let is_result = pos + 1 == meaningful.len();
        let trimmed = line.trim();

        if is_result {
            let expr = parse_expression(trimmed, *owl_line)?;
            que_lines.push(lisp_form(&expr));
            line_map.push(LineMap {
                owl_line: *owl_line,
                que_line,
                kind: LineKind::Result,
                col_shift: 1,
            });
        } else if let Some((name, rhs)) = split_assignment(trimmed) {
            let expr = parse_expression(rhs, *owl_line)?;
            que_lines.push(format!("(let {} {})", name, lisp_form(&expr)));
            let name_col = line.find(name).unwrap_or(0) as i32;
            let que_name_col = 5i32;
            line_map.push(LineMap {
                owl_line: *owl_line,
                que_line,
                kind: LineKind::Assignment,
                col_shift: name_col - que_name_col,
            });
        } else {
            return Err(TranspileError {
                message: "expected assignment or final result expression".to_string(),
                line: *owl_line,
                column: 0,
            });
        }
        que_line += 1;
    }

    Ok(TranspileResult {
        que_source: que_lines.join("\n"),
        line_map,
    })
}

pub fn map_que_position_to_owl(line_map: &[LineMap], que_line: u32, que_col: u32) -> (u32, u32) {
    for entry in line_map {
        if entry.que_line == que_line {
            let owl_col = (que_col as i32 + entry.col_shift).max(0) as u32;
            return (entry.owl_line, owl_col);
        }
    }
    (que_line, que_col)
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_string = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_string = !in_string;
            i += 1;
            continue;
        }
        if !in_string && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b'=' if depth_paren == 0 && depth_bracket == 0 => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    i += 2;
                    continue;
                }
                if i > 0 && bytes[i - 1] == b'!' {
                    i += 1;
                    continue;
                }
                if i > 0 && (bytes[i - 1] == b'<' || bytes[i - 1] == b'>') {
                    i += 1;
                    continue;
                }
                if i > 0 && bytes[i - 1] == b'.' {
                    i += 1;
                    continue;
                }
                let left = line[..i].trim();
                let right = line[i + 1..].trim();
                if left.is_empty() || right.is_empty() {
                    return None;
                }
                if !is_ident(left) {
                    return None;
                }
                return Some((left, right));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

#[derive(Debug, Clone)]
enum Expr {
    Int(String),
    Dec(String),
    Var(String),
    Call(String, Vec<Expr>),
    Vector(Vec<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
}

struct Parser<'a> {
    tokens: &'a [Token],
    index: usize,
    line: u32,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token], line: u32) -> Self {
        Self {
            tokens,
            index: 0,
            line,
        }
    }

    fn parse_expression(&mut self) -> Result<Expr, TranspileError> {
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Expr, TranspileError> {
        let mut left = self.parse_additive()?;
        while let Some(op) = self.comparison_op() {
            self.index += 1;
            let right = self.parse_additive()?;
            left = if op == "!=" || op == "!=." {
                let que_op = if op == "!=" { "=" } else { "=." };
                Expr::Unary(
                    "not".to_string(),
                    Box::new(Expr::Binary(
                        que_op.to_string(),
                        Box::new(left),
                        Box::new(right),
                    )),
                )
            } else {
                Expr::Binary(map_cmp_op(&op)?, Box::new(left), Box::new(right))
            };
        }
        Ok(left)
    }

    fn comparison_op(&self) -> Option<String> {
        match self.tokens.get(self.index) {
            Some(Token::Op(op))
                if matches!(
                    op.as_str(),
                    "==" | "!=" | "=" | "<" | "<=" | ">" | ">=" | "=." | "!=." | "<." | "<=." | ">." | ">=."
                ) =>
            {
                Some(op.clone())
            }
            _ => None,
        }
    }

    fn parse_additive(&mut self) -> Result<Expr, TranspileError> {
        let mut left = self.parse_multiplicative()?;
        while let Some(Token::Op(op)) = self.tokens.get(self.index) {
            if !matches!(op.as_str(), "+" | "-" | "+." | "-.") {
                break;
            }
            let op = op.clone();
            self.index += 1;
            let right = self.parse_multiplicative()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, TranspileError> {
        let mut left = self.parse_unary()?;
        while let Some(Token::Op(op)) = self.tokens.get(self.index) {
            if !matches!(op.as_str(), "*" | "/" | "*." | "/." | "mod" | "mod.") {
                break;
            }
            let op = op.clone();
            self.index += 1;
            let right = self.parse_unary()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, TranspileError> {
        if let Some(Token::Op(op)) = self.tokens.get(self.index) {
            if matches!(op.as_str(), "-" | "-.") {
                let op = op.clone();
                self.index += 1;
                let rhs = self.parse_unary()?;
                return Ok(Expr::Unary(op, Box::new(rhs)));
            }
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, TranspileError> {
        let mut expr = self.parse_primary()?;
        loop {
            match expr {
                Expr::Var(name) if matches!(self.tokens.get(self.index), Some(Token::LParen)) => {
                    self.index += 1;
                    let args = self.parse_arg_list()?;
                    expr = Expr::Call(name, args);
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, TranspileError> {
        let tok = self
            .tokens
            .get(self.index)
            .ok_or_else(|| self.error("unexpected end of expression"))?
            .clone();
        match tok {
            Token::Int(v) => {
                self.index += 1;
                Ok(Expr::Int(v))
            }
            Token::Dec(v) => {
                self.index += 1;
                Ok(Expr::Dec(v))
            }
            Token::Ident(name) => {
                self.index += 1;
                Ok(Expr::Var(name))
            }
            Token::LParen => {
                self.index += 1;
                let inner = self.parse_expression()?;
                self.expect_rparen()?;
                Ok(inner)
            }
            Token::LBracket => {
                self.index += 1;
                let items = self.parse_vector_items()?;
                Ok(Expr::Vector(items))
            }
            other => Err(self.error(&format!("unexpected token {:?}", other))),
        }
    }

    fn parse_vector_items(&mut self) -> Result<Vec<Expr>, TranspileError> {
        let mut items = Vec::new();
        if matches!(self.tokens.get(self.index), Some(Token::RBracket)) {
            self.index += 1;
            return Ok(items);
        }
        loop {
            items.push(self.parse_expression()?);
            match self.tokens.get(self.index) {
                Some(Token::Comma) => self.index += 1,
                Some(Token::RBracket) => {
                    self.index += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or ']' in vector literal")),
            }
        }
        Ok(items)
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>, TranspileError> {
        let mut args = Vec::new();
        if matches!(self.tokens.get(self.index), Some(Token::RParen)) {
            self.index += 1;
            return Ok(args);
        }
        loop {
            args.push(self.parse_expression()?);
            match self.tokens.get(self.index) {
                Some(Token::Comma) => self.index += 1,
                Some(Token::RParen) => {
                    self.index += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or ')' in argument list")),
            }
        }
        Ok(args)
    }

    fn expect_rparen(&mut self) -> Result<(), TranspileError> {
        if matches!(self.tokens.get(self.index), Some(Token::RParen)) {
            self.index += 1;
            Ok(())
        } else {
            Err(self.error("expected ')'"))
        }
    }

    fn error(&self, message: &str) -> TranspileError {
        TranspileError {
            message: message.to_string(),
            line: self.line,
            column: 0,
        }
    }

    fn finish(self) -> Result<(), TranspileError> {
        if self.index == self.tokens.len() {
            Ok(())
        } else {
            Err(self.error("unexpected trailing tokens"))
        }
    }
}

fn map_cmp_op(op: &str) -> Result<String, TranspileError> {
    Ok(match op {
        "==" | "=" => "=".to_string(),
        "<" | "<=" | ">" | ">=" => op.to_string(),
        "=." | "<." | "<=." | ">." | ">=." => op.to_string(),
        other => {
            return Err(TranspileError {
                message: format!("unsupported comparison operator '{}'", other),
                line: 0,
                column: 0,
            })
        }
    })
}

fn parse_expression(input: &str, line: u32) -> Result<Expr, TranspileError> {
    let tokens = tokenize(input, line)?;
    let mut parser = Parser::new(&tokens, line);
    let expr = parser.parse_expression()?;
    parser.finish()?;
    Ok(expr)
}

fn tokenize(input: &str, line: u32) -> Result<Vec<Token>, TranspileError> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b'[' => {
                out.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                out.push(Token::RBracket);
                i += 1;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
            }
            b'+' | b'*' | b'/' | b'<' | b'>' => {
                let (op, len) = read_operator(&input[i..])?;
                out.push(Token::Op(op));
                i += len;
            }
            b'-' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                    out.push(Token::Op("-.".to_string()));
                    i += 2;
                } else {
                    out.push(Token::Op("-".to_string()));
                    i += 1;
                }
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Token::Op("==".to_string()));
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                    out.push(Token::Op("=.".to_string()));
                    i += 2;
                } else {
                    out.push(Token::Op("=".to_string()));
                    i += 1;
                }
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    if i + 2 < bytes.len() && bytes[i + 2] == b'.' {
                        out.push(Token::Op("!=.".to_string()));
                        i += 3;
                    } else {
                        out.push(Token::Op("!=".to_string()));
                        i += 2;
                    }
                } else {
                    return Err(TranspileError {
                        message: "unexpected '!'".to_string(),
                        line,
                        column: i as u32,
                    });
                }
            }
            b'.' => {
                return Err(TranspileError {
                    message: "unexpected '.'".to_string(),
                    line,
                    column: i as u32,
                });
            }
            b'0'..=b'9' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let lexeme = &input[start..i];
                if is_dec_token(lexeme) {
                    out.push(Token::Dec(lexeme.to_string()));
                } else if is_int_token(lexeme) {
                    out.push(Token::Int(lexeme.to_string()));
                } else {
                    return Err(TranspileError {
                        message: format!("invalid numeric literal '{}'", lexeme),
                        line,
                        column: start as u32,
                    });
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let word = &input[start..i];
                if word == "mod" || word == "mod." {
                    out.push(Token::Op(word.to_string()));
                } else {
                    out.push(Token::Ident(word.to_string()));
                }
            }
            _ => {
                return Err(TranspileError {
                    message: format!(
                        "unexpected character '{}'",
                        input[i..].chars().next().unwrap()
                    ),
                    line,
                    column: i as u32,
                });
            }
        }
    }
    Ok(out)
}

fn read_operator(input: &str) -> Result<(String, usize), TranspileError> {
    let bytes = input.as_bytes();
    let b0 = bytes[0];
    let mut len = 1usize;
    if b0 == b'+' || b0 == b'*' || b0 == b'/' {
        if bytes.get(1) == Some(&b'.') {
            len = 2;
        }
    } else if b0 == b'<' || b0 == b'>' {
        if bytes.get(1) == Some(&b'=') {
            len = 2;
            if bytes.get(2) == Some(&b'.') {
                len = 3;
            }
        } else if bytes.get(1) == Some(&b'.') {
            len = 2;
        }
    }
    Ok((input[..len].to_string(), len))
}

fn is_int_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let start = if bytes[0] == b'-' { 1 } else { 0 };
    start < bytes.len() && bytes[start..].iter().all(|b| b.is_ascii_digit())
}

fn is_dec_token(token: &str) -> bool {
    token.contains('.')
}

fn lisp_form(expr: &Expr) -> String {
    match expr {
        Expr::Int(v) | Expr::Dec(v) => v.clone(),
        Expr::Var(v) => v.clone(),
        Expr::Unary(op, rhs) => format!("({} {})", op, lisp_form(rhs)),
        Expr::Binary(op, lhs, rhs) => format!("({} {} {})", op, lisp_form(lhs), lisp_form(rhs)),
        Expr::Call(name, args) => {
            let mut out = String::new();
            write!(out, "({}", name).unwrap();
            for arg in args {
                write!(out, " {}", lisp_form(arg)).unwrap();
            }
            out.push(')');
            out
        }
        Expr::Vector(items) => {
            let mut out = String::from("(vector");
            for item in items {
                write!(out, " {}", lisp_form(item)).unwrap();
            }
            out.push(')');
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transpiles_assignments_and_result() {
        let out = transpile_owlgebra_to_que("x = 11\ny = 31\nx + y").unwrap();
        assert_eq!(out.que_source, "(let x 11)\n(let y 31)\n(+ x y)");
    }

    #[test]
    fn transpiles_decimal_ops() {
        let out = transpile_owlgebra_to_que("x = 11.0\ny = 31.5\nx +. y").unwrap();
        assert_eq!(out.que_source, "(let x 11.0)\n(let y 31.5)\n(+. x y)");
    }

    #[test]
    fn transpiles_vector_and_call() {
        let out = transpile_owlgebra_to_que("xs = [1, 2, 3, 4]\nsum(xs)").unwrap();
        assert_eq!(out.que_source, "(let xs (vector 1 2 3 4))\n(sum xs)");
    }

    #[test]
    fn transpiles_equation_check() {
        let out = transpile_owlgebra_to_que("11 + 8 + 23 == 42").unwrap();
        assert_eq!(out.que_source, "(= (+ (+ 11 8) 23) 42)");
    }
}
