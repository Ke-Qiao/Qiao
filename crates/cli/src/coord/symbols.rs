//! L3 symbol-level conflict analysis (Phase 4):
//! Zero-dependency structural symbol extractor for common languages (Rust, Swift, TypeScript/JS,
//! Python, Go, C/C++/Java/Kotlin) mapping `BaseHunk` intervals to enclosing qualified symbols.
use qiao_protocol::coordination::BaseHunk;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolSpan {
    pub name: String,
    pub kind: &'static str,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Swift,
    JsTs,
    Go,
    Python,
    CLike,
}

fn detect_lang(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(Lang::Rust),
        "swift" => Some(Lang::Swift),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Lang::JsTs),
        "go" => Some(Lang::Go),
        "py" | "pyi" => Some(Lang::Python),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "java" | "kt" | "kts" | "cs" | "m" | "mm" => {
            Some(Lang::CLike)
        }
        _ => None,
    }
}

/// Extract structural symbol spans (1-based inclusive line numbers) for `path`.
pub fn extract_symbols(path: &str, source: &str) -> Vec<SymbolSpan> {
    let Some(lang) = detect_lang(path) else {
        return Vec::new();
    };
    match lang {
        Lang::Python => extract_python_symbols(source),
        _ => extract_brace_symbols(lang, source),
    }
}

/// Map `hunks` (base-coordinate intervals from `git diff -U0`) to the most specific enclosing
/// qualified symbols in `source`. When a hunk lies inside both a container (`Foo`) and a nested
/// member (`Foo::bar`), only the specific member (`Foo::bar`) is returned so sibling methods
/// inside the same `impl`/`class` do not produce false symbol collisions.
pub fn symbols_for_hunks(path: &str, source: &str, hunks: &[BaseHunk]) -> Vec<String> {
    if hunks.is_empty() {
        return Vec::new();
    }
    let spans = extract_symbols(path, source);
    if spans.is_empty() {
        return Vec::new();
    }
    let mut result = BTreeSet::new();
    for hunk in hunks {
        let h_start = hunk.start.max(1);
        let h_end = if hunk.len == 0 {
            h_start.saturating_add(1)
        } else {
            h_start.saturating_add(hunk.len.saturating_sub(1))
        };
        let overlapping: Vec<&SymbolSpan> = spans
            .iter()
            .filter(|s| s.start_line <= h_end && s.end_line >= h_start)
            .collect();
        if overlapping.is_empty() {
            continue;
        }
        // Drop any container symbol that strictly encloses a more specific overlapping symbol
        // that already covers the hunk (or has a narrower span overlapping the same hunk).
        for sym in &overlapping {
            let has_narrower_child = overlapping.iter().any(|other| {
                other.name != sym.name
                    && other.start_line >= sym.start_line
                    && other.end_line <= sym.end_line
                    && (other.start_line > sym.start_line || other.end_line < sym.end_line)
                    && other.name.starts_with(&format!("{}::", sym.name))
            });
            if !has_narrower_child {
                result.insert(sym.name.clone());
            }
        }
    }
    result.into_iter().collect()
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn take_ident(s: &str) -> Option<&str> {
    let trimmed = s.trim_start();
    let end = trimmed
        .bytes()
        .take_while(|&b| is_ident_char(b))
        .count();
    (end > 0).then(|| &trimmed[..end])
}

/// Strip comments and string literal interiors from a line while tracking multi-line `/* ... */`
/// state so brace counting never gets fooled by braces in comments or strings.
fn strip_code_line(line: &str, in_block_comment: &mut bool) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut in_string: Option<u8> = None;
    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(quote) = in_string {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == quote {
                in_string = None;
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'`' {
            in_string = Some(bytes[i]);
            i += 1;
            continue;
        }
        // Handle single-quoted char/string literals carefully (avoid Rust lifetimes like `'a`).
        if bytes[i] == b'\'' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\\' && i + 3 < bytes.len() && bytes[i + 3] == b'\'' {
                i += 4;
                continue;
            }
            if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                i += 3;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn find_keyword_ident<'a>(code: &'a str, kw: &str) -> Option<&'a str> {
    let mut offset = 0;
    while let Some(pos) = code[offset..].find(kw) {
        let abs = offset + pos;
        let before_ok = abs == 0 || !is_ident_char(code.as_bytes()[abs - 1]);
        let after = abs + kw.len();
        let after_ok = after < code.len() && !is_ident_char(code.as_bytes()[after]);
        if before_ok && after_ok {
            let rest = code[after..].trim_start();
            // Skip optional generic params right after `impl<T>`
            let rest = if kw == "impl" && rest.starts_with('<') {
                skip_angle_brackets(rest)
            } else {
                rest
            };
            return take_ident(rest);
        }
        offset = abs + kw.len();
    }
    None
}

fn skip_angle_brackets(s: &str) -> &str {
    let mut depth = 0i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth <= 0 {
                    return s[idx + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    s
}

fn parse_rust_decl(trimmed: &str) -> Option<(&'static str, String)> {
    if let Some(name) = find_keyword_ident(trimmed, "fn") {
        return Some(("fn", name.to_owned()));
    }
    if let Some(name) = find_keyword_ident(trimmed, "struct") {
        return Some(("struct", name.to_owned()));
    }
    if let Some(name) = find_keyword_ident(trimmed, "enum") {
        return Some(("enum", name.to_owned()));
    }
    if let Some(name) = find_keyword_ident(trimmed, "trait") {
        return Some(("trait", name.to_owned()));
    }
    if let Some(name) = find_keyword_ident(trimmed, "mod") {
        return Some(("mod", name.to_owned()));
    }
    if trimmed.starts_with("impl") && trimmed.as_bytes().get(4).is_some_and(|&b| !is_ident_char(b)) {
        // Handle `impl<T> Trait for Type` -> extract `Type`, or `impl<T> Type` -> `Type`.
        let after_impl = trimmed[4..].trim_start();
        let after_gen = if after_impl.starts_with('<') {
            skip_angle_brackets(after_impl)
        } else {
            after_impl
        };
        let target = if let Some(idx) = after_gen.find(" for ") {
            after_gen[idx + 5..].trim_start()
        } else {
            after_gen
        };
        if let Some(name) = take_ident(target) {
            return Some(("impl", name.to_owned()));
        }
    }
    None
}

fn parse_swift_decl(trimmed: &str) -> Option<(&'static str, String)> {
    for (kw, kind) in [
        ("func", "func"),
        ("struct", "struct"),
        ("class", "class"),
        ("enum", "enum"),
        ("actor", "actor"),
        ("protocol", "protocol"),
        ("extension", "extension"),
    ] {
        if let Some(name) = find_keyword_ident(trimmed, kw) {
            return Some((kind, name.to_owned()));
        }
    }
    if trimmed.contains("init(") || trimmed.contains("init?(") {
        return Some(("init", "init".into()));
    }
    None
}

fn parse_jsts_decl(trimmed: &str) -> Option<(&'static str, String)> {
    for (kw, kind) in [
        ("function", "function"),
        ("class", "class"),
        ("interface", "interface"),
        ("enum", "enum"),
    ] {
        if let Some(name) = find_keyword_ident(trimmed, kw) {
            return Some((kind, name.to_owned()));
        }
    }
    // Arrow function / const function: `export const foo = (...) => {`
    if (trimmed.contains("const ") || trimmed.contains("let "))
        && trimmed.contains("=>")
        && let Some(name) = find_keyword_ident(trimmed, "const")
            .or_else(|| find_keyword_ident(trimmed, "let"))
    {
        return Some(("function", name.to_owned()));
    }
    // Class method: `async foo(a, b) {` or `foo(a: string): void {`
    if trimmed.contains('(')
        && !trimmed.starts_with("if")
        && !trimmed.starts_with("for")
        && !trimmed.starts_with("while")
        && !trimmed.starts_with("switch")
        && !trimmed.starts_with("catch")
        && !trimmed.starts_with("return")
    {
        let before_paren = trimmed.split('(').next()?.trim_end();
        let last_tok = before_paren.split_whitespace().last()?;
        if let Some(name) = take_ident(last_tok)
            && !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "new")
        {
            return Some(("method", name.to_owned()));
        }
    }
    None
}

fn parse_go_decl(trimmed: &str) -> Option<(&'static str, String)> {
    if let Some(rest) = trimmed.strip_prefix("func ") {
        let rest = rest.trim_start();
        if let Some(after_open) = rest.strip_prefix('(') {
            // Method with receiver: `func (s *Server) Handle(...)`
            let (recv, tail) = after_open.split_once(')')?;
            let recv_type = recv
                .split_whitespace()
                .last()
                .map(|s| s.trim_start_matches('*'))
                .and_then(take_ident);
            let method = take_ident(tail.trim_start())?;
            let qualified = match recv_type {
                Some(r) => format!("{r}::{method}"),
                None => method.to_owned(),
            };
            return Some(("func", qualified));
        }
        if let Some(name) = take_ident(rest) {
            return Some(("func", name.to_owned()));
        }
    }
    if let Some(name) = find_keyword_ident(trimmed, "type") {
        return Some(("type", name.to_owned()));
    }
    None
}

fn parse_clike_decl(trimmed: &str) -> Option<(&'static str, String)> {
    for (kw, kind) in [
        ("class", "class"),
        ("struct", "struct"),
        ("interface", "interface"),
        ("enum", "enum"),
        ("fun", "fun"),
    ] {
        if let Some(name) = find_keyword_ident(trimmed, kw) {
            return Some((kind, name.to_owned()));
        }
    }
    if trimmed.contains('(')
        && !trimmed.starts_with("if")
        && !trimmed.starts_with("for")
        && !trimmed.starts_with("while")
        && !trimmed.starts_with("switch")
        && !trimmed.starts_with("catch")
        && !trimmed.starts_with("return")
    {
        let before_paren = trimmed.split('(').next()?.trim_end();
        let last_tok = before_paren
            .split_whitespace()
            .last()?
            .trim_start_matches('*');
        if let Some(name) = take_ident(last_tok)
            && !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "return")
        {
            return Some(("fn", name.to_owned()));
        }
    }
    None
}

fn parse_decl(lang: Lang, trimmed: &str) -> Option<(&'static str, String)> {
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
        return None;
    }
    match lang {
        Lang::Rust => parse_rust_decl(trimmed),
        Lang::Swift => parse_swift_decl(trimmed),
        Lang::JsTs => parse_jsts_decl(trimmed),
        Lang::Go => parse_go_decl(trimmed),
        Lang::CLike => parse_clike_decl(trimmed),
        Lang::Python => None,
    }
}

struct OpenFrame {
    name: String,
    kind: &'static str,
    start_line: u32,
    target_depth: i32,
}

fn extract_brace_symbols(lang: Lang, source: &str) -> Vec<SymbolSpan> {
    let mut spans = Vec::new();
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut pending: Option<(&'static str, String, u32)> = None;
    let mut in_block_comment = false;
    let mut depth: i32 = 0;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let code = strip_code_line(raw_line, &mut in_block_comment);
        let trimmed = code.trim();

        if pending.is_none()
            && let Some((kind, name)) = parse_decl(lang, trimmed)
        {
            pending = Some((kind, name, line_no));
        }

        for ch in code.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    if let Some((kind, raw_name, start_line)) = pending.take() {
                        let qualified = if let Some(parent) = stack.last()
                            && matches!(
                                parent.kind,
                                "impl" | "struct" | "class" | "enum" | "trait" | "protocol" | "actor" | "extension" | "mod" | "interface"
                            )
                            && !raw_name.contains("::")
                        {
                            format!("{}::{raw_name}", parent.name)
                        } else {
                            raw_name
                        };
                        stack.push(OpenFrame {
                            name: qualified,
                            kind,
                            start_line,
                            target_depth: depth,
                        });
                    }
                }
                '}' => {
                    while let Some(top) = stack.last() {
                        if top.target_depth == depth {
                            let closed = stack.pop().unwrap();
                            spans.push(SymbolSpan {
                                name: closed.name,
                                kind: closed.kind,
                                start_line: closed.start_line,
                                end_line: line_no,
                            });
                        } else {
                            break;
                        }
                    }
                    depth = (depth - 1).max(0);
                }
                ';' => {
                    // Forward declaration / trait method signature / `mod foo;` with no body.
                    if pending.is_some() {
                        pending = None;
                    }
                }
                _ => {}
            }
        }
    }

    // Close any unclosed frames at EOF.
    let eof_line = source.lines().count().max(1) as u32;
    while let Some(frame) = stack.pop() {
        spans.push(SymbolSpan {
            name: frame.name,
            kind: frame.kind,
            start_line: frame.start_line,
            end_line: eof_line,
        });
    }
    spans.sort_by_key(|s| (s.start_line, s.end_line));
    spans
}

fn extract_python_symbols(source: &str) -> Vec<SymbolSpan> {
    struct PyFrame {
        name: String,
        kind: &'static str,
        start_line: u32,
        indent: usize,
    }
    let mut spans = Vec::new();
    let mut stack: Vec<PyFrame> = Vec::new();
    let mut last_code_line: u32 = 1;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();

        while let Some(top) = stack.last() {
            if indent <= top.indent {
                let closed = stack.pop().unwrap();
                spans.push(SymbolSpan {
                    name: closed.name,
                    kind: closed.kind,
                    start_line: closed.start_line,
                    end_line: last_code_line.max(closed.start_line),
                });
            } else {
                break;
            }
        }

        let decl = trimmed
            .strip_prefix("async def ")
            .map(|r| ("def", r))
            .or_else(|| trimmed.strip_prefix("def ").map(|r| ("def", r)))
            .or_else(|| trimmed.strip_prefix("class ").map(|r| ("class", r)));

        if let Some((kind, rest)) = decl
            && let Some(raw_name) = take_ident(rest)
        {
            let qualified = if let Some(parent) = stack.last()
                && parent.kind == "class"
            {
                format!("{}::{raw_name}", parent.name)
            } else {
                raw_name.to_owned()
            };
            stack.push(PyFrame {
                name: qualified,
                kind,
                start_line: line_no,
                indent,
            });
        }
        last_code_line = line_no;
    }

    while let Some(frame) = stack.pop() {
        spans.push(SymbolSpan {
            name: frame.name,
            kind: frame.kind,
            start_line: frame.start_line,
            end_line: last_code_line.max(frame.start_line),
        });
    }
    spans.sort_by_key(|s| (s.start_line, s.end_line));
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_rust_impl_methods_precisely_without_container_false_positives() {
        let src = r#"
pub struct Worker {
    pub id: u32,
}

impl Worker {
    pub fn start(
        &mut self,
    ) -> bool {
        let msg = "{ not a brace }";
        let ok = true;
        ok
    }

    pub fn stop(&mut self) {
        let done = true;
        let _ = done;
    }
}
"#;
        // Edit inside `start` (line 11) vs edit inside `stop` (line 16) -> completely disjoint!
        let syms_a = symbols_for_hunks("crates/core/src/worker.rs", src, &[BaseHunk { start: 11, len: 1 }]);
        let syms_b = symbols_for_hunks("crates/core/src/worker.rs", src, &[BaseHunk { start: 16, len: 1 }]);
        assert_eq!(syms_a, vec!["Worker::start"]);
        assert_eq!(syms_b, vec!["Worker::stop"]);

        // Two distant edits inside the SAME function `start` (lines 10 and 12) -> shared symbol!
        let syms_a2 = symbols_for_hunks("crates/core/src/worker.rs", src, &[BaseHunk { start: 10, len: 1 }]);
        let syms_b2 = symbols_for_hunks("crates/core/src/worker.rs", src, &[BaseHunk { start: 12, len: 1 }]);
        assert_eq!(syms_a2, vec!["Worker::start"]);
        assert_eq!(syms_b2, vec!["Worker::start"]);
    }

    #[test]
    fn extracts_swift_and_python_nested_symbols() {
        let swift = "struct Coord {\n    func sync() {\n        let a = 1\n    }\n    func scan() {\n        let b = 2\n    }\n}\n";
        assert_eq!(
            symbols_for_hunks("Coord.swift", swift, &[BaseHunk { start: 3, len: 1 }]),
            vec!["Coord::sync"]
        );
        assert_eq!(
            symbols_for_hunks("Coord.swift", swift, &[BaseHunk { start: 6, len: 1 }]),
            vec!["Coord::scan"]
        );

        let py = "class Engine:\n    def run(self):\n        x = 1\n        return x\n\n    def halt(self):\n        return False\n";
        assert_eq!(
            symbols_for_hunks("engine.py", py, &[BaseHunk { start: 3, len: 1 }]),
            vec!["Engine::run"]
        );
        assert_eq!(
            symbols_for_hunks("engine.py", py, &[BaseHunk { start: 7, len: 1 }]),
            vec!["Engine::halt"]
        );
    }
}
