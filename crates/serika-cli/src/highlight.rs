//! A small, fast syntax highlighter for code blocks and diffs.
//!
//! It works a line at a time (code streams in line by line) and carries a little state
//! across lines for block comments and multi-line strings. It knows the token shapes of
//! the common language families rather than full grammars: keywords, strings, numbers,
//! comments, types, calls, attributes, and markup tags. That is what makes code readable
//! at a glance, and it costs nothing at startup.

use crate::style::{Rgb, Span, Style};

const KEYWORD: Rgb = Rgb(199, 146, 234);
const STRING: Rgb = Rgb(195, 232, 141);
const NUMBER: Rgb = Rgb(247, 140, 108);
const COMMENT: Rgb = Rgb(112, 120, 135);
const TYPE: Rgb = Rgb(255, 203, 107);
const FUNC: Rgb = Rgb(130, 170, 255);
const ATTR: Rgb = Rgb(137, 221, 255);
const TAG: Rgb = Rgb(240, 113, 120);
pub const CODE: Rgb = Rgb(212, 214, 222);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    CLike,
    Js,
    Go,
    Python,
    Shell,
    PowerShell,
    Ruby,
    Lua,
    Sql,
    Json,
    Toml,
    Yaml,
    Markup,
    Css,
    Diff,
    Plain,
}

pub fn lang(name: &str) -> Lang {
    let name = name.trim().trim_start_matches('.').to_ascii_lowercase();
    // ```rust,ignore and ```py title="x" both name the language first.
    let name = name.split([',', ' ', '{']).next().unwrap_or("");
    match name {
        "rust" | "rs" => Lang::Rust,
        "c" | "h" | "cpp" | "c++" | "cc" | "hpp" | "cxx" | "java" | "cs" | "csharp" | "c#" | "kotlin" | "kt"
        | "kts" | "swift" | "dart" | "scala" | "zig" | "php" | "objc" | "objective-c" | "groovy" | "gradle"
        | "proto" | "glsl" | "hlsl" | "qml" | "d" | "v" => Lang::CLike,
        "js" | "javascript" | "jsx" | "ts" | "typescript" | "tsx" | "mjs" | "cjs" | "node" => Lang::Js,
        "go" | "golang" => Lang::Go,
        "py" | "python" | "python3" | "py3" | "pyi" => Lang::Python,
        "sh" | "bash" | "zsh" | "shell" | "console" | "fish" | "ksh" | "shellsession" | "make" | "makefile"
        | "dockerfile" | "docker" | "cmake" | "nix" | "r" | "perl" | "pl" | "elixir" | "ex" | "exs"
        | "dotenv" | "env" => Lang::Shell,
        "ps" | "ps1" | "psm1" | "powershell" | "pwsh" | "bat" | "cmd" | "batch" => Lang::PowerShell,
        "rb" | "ruby" | "crystal" => Lang::Ruby,
        "lua" | "luau" | "haskell" | "hs" => Lang::Lua,
        "sql" | "psql" | "mysql" | "sqlite" | "postgres" | "postgresql" | "plsql" => Lang::Sql,
        "json" | "jsonc" | "json5" | "jsonl" | "ndjson" => Lang::Json,
        "toml" | "ini" | "cfg" | "conf" | "properties" | "editorconfig" | "gitconfig" => Lang::Toml,
        "yaml" | "yml" => Lang::Yaml,
        "html" | "xml" | "svg" | "htm" | "xhtml" | "vue" | "svelte" | "xaml" | "plist" | "csproj" | "ui" => {
            Lang::Markup
        }
        "css" | "scss" | "sass" | "less" => Lang::Css,
        "diff" | "patch" | "udiff" => Lang::Diff,
        _ => Lang::Plain,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    Comment(&'static str),
    Str(&'static str),
}

/// What is still open at the end of a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    open: Option<Open>,
}

struct Syntax {
    line_comments: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    triple: bool,
    keywords: &'static [&'static str],
    constants: &'static [&'static str],
    caps_are_types: bool,
    case_insensitive: bool,
    vars: bool,
}

const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
    "static", "struct", "super", "trait", "type", "unsafe", "use", "where", "while", "yield", "macro_rules",
];
const RUST_CONST: &[&str] = &["true", "false", "None", "Some", "Ok", "Err"];
const C_KW: &[&str] = &[
    "abstract", "auto", "break", "case", "catch", "class", "const", "continue", "default", "delete", "do",
    "else", "enum", "explicit", "export", "extends", "extern", "final", "finally", "for", "fun", "func", "goto",
    "if", "implements", "import", "inline", "interface", "internal", "is", "namespace", "new", "operator",
    "override", "package", "private", "protected", "public", "return", "sealed", "static", "struct", "switch",
    "template", "this", "throw", "throws", "try", "typedef", "typename", "union", "using", "val", "var",
    "virtual", "void", "volatile", "while", "int", "char", "float", "double", "long", "short", "unsigned",
    "signed", "bool", "boolean", "byte", "string", "let", "guard", "defer", "init", "self", "async", "await",
    "echo", "function", "fn", "pub", "comptime", "when", "object", "data", "suspend", "lateinit", "readonly",
    "sizeof", "constexpr", "noexcept", "nullptr_t", "mut", "in", "out", "ref", "yield", "where", "with",
];
const C_CONST: &[&str] = &["true", "false", "null", "nullptr", "NULL", "nil", "undefined", "TRUE", "FALSE"];
const JS_KW: &[&str] = &[
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete",
    "do", "else", "export", "extends", "finally", "for", "from", "function", "get", "if", "import", "in",
    "instanceof", "interface", "let", "new", "of", "return", "set", "static", "super", "switch", "this", "throw",
    "try", "type", "typeof", "var", "void", "while", "with", "yield", "enum", "implements", "private",
    "protected", "public", "readonly", "abstract", "declare", "namespace", "keyof", "as", "satisfies",
];
const JS_CONST: &[&str] = &["true", "false", "null", "undefined", "NaN", "Infinity"];
const GO_KW: &[&str] = &[
    "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go",
    "goto", "if", "import", "interface", "map", "package", "range", "return", "select", "struct", "switch",
    "type", "var",
];
const GO_CONST: &[&str] = &["true", "false", "nil", "iota"];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else",
    "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield", "match", "case", "self",
];
const PY_CONST: &[&str] = &["True", "False", "None"];
const SH_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "in", "function",
    "return", "export", "local", "readonly", "unset", "source", "alias", "set", "shift", "exit", "cd", "echo",
    "sudo", "FROM", "RUN", "CMD", "COPY", "ADD", "ENV", "ARG", "WORKDIR", "ENTRYPOINT", "EXPOSE", "USER",
    "VOLUME", "LABEL",
];
const PS_KW: &[&str] = &[
    "if", "else", "elseif", "foreach", "for", "while", "do", "until", "switch", "function", "param", "return",
    "try", "catch", "finally", "throw", "begin", "process", "end", "filter", "in", "break", "continue", "echo",
    "set", "goto", "call", "exit", "rem", "not", "exist",
];
const PS_CONST: &[&str] = &["$true", "$false", "$null"];
const RB_KW: &[&str] = &[
    "alias", "and", "begin", "break", "case", "class", "def", "defined?", "do", "else", "elsif", "end",
    "ensure", "for", "if", "in", "module", "next", "not", "or", "redo", "rescue", "retry", "return", "self",
    "super", "then", "undef", "unless", "until", "when", "while", "yield", "require", "attr_accessor",
];
const RB_CONST: &[&str] = &["true", "false", "nil"];
const LUA_KW: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in", "local", "not", "or",
    "repeat", "return", "then", "until", "while", "where", "let", "data", "module", "import", "instance",
];
const LUA_CONST: &[&str] = &["true", "false", "nil"];
const SQL_KW: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "insert", "into", "values", "update", "set", "delete",
    "create", "table", "drop", "alter", "add", "index", "on", "join", "left", "right", "inner", "outer", "group",
    "by", "order", "having", "limit", "offset", "as", "distinct", "union", "all", "primary", "key", "foreign",
    "references", "default", "unique", "constraint", "begin", "commit", "rollback", "transaction", "view",
    "case", "when", "then", "else", "end", "is", "in", "exists", "like", "between", "returning", "with", "if",
    "integer", "text", "varchar", "int", "bigint", "boolean", "real", "blob", "serial", "timestamp", "count",
];
const SQL_CONST: &[&str] = &["null", "true", "false"];
const CSS_KW: &[&str] = &["important", "media", "import", "keyframes", "from", "to", "supports", "font-face", "root"];
const NONE: &[&str] = &[];

fn syntax(lang: Lang) -> Syntax {
    let base = Syntax {
        line_comments: &["//"],
        block: Some(("/*", "*/")),
        quotes: &['"', '\''],
        triple: false,
        keywords: NONE,
        constants: NONE,
        caps_are_types: true,
        case_insensitive: false,
        vars: false,
    };
    match lang {
        Lang::Rust => Syntax { quotes: &['"', '\''], keywords: RUST_KW, constants: RUST_CONST, ..base },
        Lang::CLike => Syntax { keywords: C_KW, constants: C_CONST, vars: true, ..base },
        Lang::Js => Syntax { quotes: &['"', '\'', '`'], keywords: JS_KW, constants: JS_CONST, ..base },
        Lang::Go => Syntax { quotes: &['"', '\'', '`'], keywords: GO_KW, constants: GO_CONST, ..base },
        Lang::Python => Syntax {
            line_comments: &["#"],
            block: None,
            triple: true,
            keywords: PY_KW,
            constants: PY_CONST,
            ..base
        },
        Lang::Shell => Syntax {
            line_comments: &["#"],
            block: None,
            keywords: SH_KW,
            constants: NONE,
            caps_are_types: false,
            vars: true,
            ..base
        },
        Lang::PowerShell => Syntax {
            line_comments: &["#", "::", "REM ", "rem "],
            block: Some(("<#", "#>")),
            keywords: PS_KW,
            constants: PS_CONST,
            caps_are_types: false,
            case_insensitive: true,
            vars: true,
            ..base
        },
        Lang::Ruby => Syntax {
            line_comments: &["#"],
            block: None,
            keywords: RB_KW,
            constants: RB_CONST,
            vars: false,
            ..base
        },
        Lang::Lua => Syntax {
            line_comments: &["--"],
            block: Some(("--[[", "]]")),
            keywords: LUA_KW,
            constants: LUA_CONST,
            ..base
        },
        Lang::Sql => Syntax {
            line_comments: &["--"],
            keywords: SQL_KW,
            constants: SQL_CONST,
            caps_are_types: false,
            case_insensitive: true,
            ..base
        },
        Lang::Json => Syntax {
            line_comments: &["//"],
            quotes: &['"'],
            keywords: NONE,
            constants: &["true", "false", "null"],
            caps_are_types: false,
            ..base
        },
        Lang::Toml | Lang::Yaml => Syntax {
            line_comments: &["#", ";"],
            block: None,
            keywords: NONE,
            constants: &["true", "false", "null", "yes", "no", "on", "off", "~"],
            caps_are_types: false,
            ..base
        },
        Lang::Css => Syntax { keywords: CSS_KW, caps_are_types: false, ..base },
        Lang::Markup | Lang::Diff | Lang::Plain => base,
    }
}

/// Collects spans, merging neighbours that share a style.
#[derive(Default)]
struct Out {
    spans: Vec<Span>,
}

impl Out {
    fn push(&mut self, text: impl Into<String>, color: Option<Rgb>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        let style = match color {
            Some(c) if c == COMMENT => Style::new().fg(c).italic(),
            Some(c) => Style::new().fg(c),
            None => Style::new().fg(CODE),
        };
        match self.spans.last_mut() {
            Some(last) if last.style == style => last.text.push_str(&text),
            _ => self.spans.push(Span::styled(text, style)),
        }
    }
}

fn starts(rest: &[char], pat: &str) -> bool {
    let mut i = 0;
    for p in pat.chars() {
        if rest.get(i) != Some(&p) {
            return false;
        }
        i += 1;
    }
    true
}

fn find(chars: &[char], from: usize, pat: &str) -> Option<usize> {
    (from..chars.len()).find(|&i| starts(&chars[i..], pat))
}

fn collect(chars: &[char], a: usize, b: usize) -> String {
    chars[a..b.min(chars.len())].iter().collect()
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Highlight one line of code. `state` carries what stays open into the next line.
pub fn line(text: &str, lang: Lang, state: &mut State) -> Vec<Span> {
    match lang {
        Lang::Plain => return vec![Span::styled(text, Style::new().fg(CODE))],
        Lang::Diff => return diff_line(text),
        _ => {}
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = Out::default();
    let mut i = 0;
    if let Some(open) = state.open.take() {
        let (close, color) = match open {
            Open::Comment(c) => (c, COMMENT),
            Open::Str(c) => (c, STRING),
        };
        match find(&chars, 0, close) {
            Some(end) => {
                let end = end + close.chars().count();
                out.push(collect(&chars, 0, end), Some(color));
                i = end;
            }
            None => {
                out.push(text, Some(color));
                state.open = Some(open);
                return out.spans;
            }
        }
    }
    if lang == Lang::Markup {
        markup(&chars, i, &mut out, state);
        return out.spans;
    }
    let syn = syntax(lang);
    // Keys at the start of config lines: `name = value` and `name: value`.
    if matches!(lang, Lang::Toml | Lang::Yaml) && i == 0 {
        let trimmed = text.trim_start();
        let lead = chars.len() - trimmed.chars().count();
        if trimmed.starts_with('[') && lang == Lang::Toml {
            out.push(collect(&chars, 0, chars.len()), Some(TYPE));
            return out.spans;
        }
        let body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let skip = trimmed.chars().count() - body.chars().count();
        let sep = if lang == Lang::Toml { '=' } else { ':' };
        if let Some(pos) = body.find(sep) {
            let key = &body[..pos];
            let k = key.trim();
            let ok = !k.is_empty()
                && (!k.contains(['"', '\'', '#', ' ', '{', '(']) || (k.len() > 1 && k.starts_with('"') && k.ends_with('"')));
            if ok && !body.starts_with('#') {
                out.push(collect(&chars, 0, lead + skip), None);
                let key_len = key.chars().count();
                out.push(collect(&chars, lead + skip, lead + skip + key_len), Some(FUNC));
                i = lead + skip + key_len;
            }
        }
    }
    while i < chars.len() {
        let c = chars[i];
        let rest = &chars[i..];
        // Line comments.
        if syn.line_comments.iter().any(|m| starts(rest, m)) {
            let shell_hash = matches!(lang, Lang::Shell | Lang::Toml | Lang::Yaml | Lang::PowerShell) && c == '#';
            let ok = !shell_hash || i == 0 || chars[i - 1].is_whitespace();
            let word_like = syn.line_comments.iter().any(|m| m.ends_with(' ')) && i > 0 && !chars[i - 1].is_whitespace();
            if ok && !word_like && !(c == ':' && i > 0 && lang == Lang::PowerShell) {
                out.push(collect(&chars, i, chars.len()), Some(COMMENT));
                return out.spans;
            }
        }
        if let Some((open, close)) = syn.block {
            if starts(rest, open) {
                let from = i + open.chars().count();
                match find(&chars, from, close) {
                    Some(end) => {
                        let end = end + close.chars().count();
                        out.push(collect(&chars, i, end), Some(COMMENT));
                        i = end;
                        continue;
                    }
                    None => {
                        out.push(collect(&chars, i, chars.len()), Some(COMMENT));
                        state.open = Some(Open::Comment(close));
                        return out.spans;
                    }
                }
            }
        }
        // Strings.
        if syn.quotes.contains(&c) {
            if lang == Lang::Rust && c == '\'' && !rust_char_literal(rest) {
                // A lifetime or loop label: 'a, 'static.
                let mut j = i + 1;
                while j < chars.len() && is_ident(chars[j]) {
                    j += 1;
                }
                out.push(collect(&chars, i, j), Some(KEYWORD));
                i = j;
                continue;
            }
            if syn.triple && (starts(rest, "\"\"\"") || starts(rest, "'''")) {
                let delim: &'static str = if c == '"' { "\"\"\"" } else { "'''" };
                match find(&chars, i + 3, delim) {
                    Some(end) => {
                        out.push(collect(&chars, i, end + 3), Some(STRING));
                        i = end + 3;
                        continue;
                    }
                    None => {
                        out.push(collect(&chars, i, chars.len()), Some(STRING));
                        state.open = Some(Open::Str(delim));
                        return out.spans;
                    }
                }
            }
            let mut j = i + 1;
            let mut closed = false;
            while j < chars.len() {
                if chars[j] == '\\' && !(lang == Lang::Shell && c == '\'') {
                    j += 2;
                    continue;
                }
                if chars[j] == c {
                    closed = true;
                    j += 1;
                    break;
                }
                j += 1;
            }
            let j = j.min(chars.len());
            if !closed && c == '`' && lang == Lang::Js {
                out.push(collect(&chars, i, j), Some(STRING));
                state.open = Some(Open::Str("`"));
                return out.spans;
            }
            // A JSON string followed by ':' is a key.
            let color = if lang == Lang::Json && chars[j..].iter().find(|ch| !ch.is_whitespace()) == Some(&':') {
                FUNC
            } else {
                STRING
            };
            out.push(collect(&chars, i, j), Some(color));
            i = j;
            continue;
        }
        // Numbers.
        if c.is_ascii_digit() && (i == 0 || !is_ident(chars[i - 1])) {
            let mut j = i + 1;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric()
                    || chars[j] == '_'
                    || chars[j] == '.' && chars.get(j + 1).is_some_and(|n| n.is_ascii_digit()))
            {
                j += 1;
            }
            out.push(collect(&chars, i, j), Some(NUMBER));
            i = j;
            continue;
        }
        // Attributes, decorators, and annotations.
        if lang == Lang::Rust && c == '#' && matches!(chars.get(i + 1), Some('[') | Some('!')) {
            let end = find(&chars, i, "]").map(|e| e + 1).unwrap_or(chars.len());
            out.push(collect(&chars, i, end), Some(ATTR));
            i = end;
            continue;
        }
        if c == '@' && chars.get(i + 1).is_some_and(|n| is_ident_start(*n)) && !matches!(lang, Lang::Shell | Lang::Sql) {
            let mut j = i + 1;
            while j < chars.len() && (is_ident(chars[j]) || chars[j] == '.') {
                j += 1;
            }
            out.push(collect(&chars, i, j), Some(ATTR));
            i = j;
            continue;
        }
        // Variables: $name, ${name}, %NAME%.
        if syn.vars && c == '$' {
            let mut j = i + 1;
            if chars.get(j) == Some(&'{') {
                j = find(&chars, j, "}").map(|e| e + 1).unwrap_or(chars.len());
            } else {
                while j < chars.len() && (is_ident(chars[j]) || chars[j] == ':') {
                    j += 1;
                }
            }
            if j > i + 1 {
                let word = collect(&chars, i, j);
                let color = if syn.constants.iter().any(|k| k.eq_ignore_ascii_case(&word)) { NUMBER } else { ATTR };
                out.push(word, Some(color));
                i = j;
                continue;
            }
        }
        // CSS colours and property names.
        if lang == Lang::Css && c == '#' && chars.get(i + 1).is_some_and(|n| n.is_ascii_hexdigit()) {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_hexdigit() {
                j += 1;
            }
            out.push(collect(&chars, i, j), Some(NUMBER));
            i = j;
            continue;
        }
        if is_ident_start(c) {
            let mut j = i + 1;
            while j < chars.len() && (is_ident(chars[j]) || (lang == Lang::Css && chars[j] == '-')) {
                j += 1;
            }
            // Ruby's `defined?` and method names ending in ? or !.
            let word = collect(&chars, i, j);
            let next = chars[j..].iter().copied().find(|ch| !ch.is_whitespace());
            let is_kw = if syn.case_insensitive {
                syn.keywords.iter().any(|k| k.eq_ignore_ascii_case(&word))
            } else {
                syn.keywords.contains(&word.as_str())
            };
            let is_const = if syn.case_insensitive {
                syn.constants.iter().any(|k| k.eq_ignore_ascii_case(&word))
            } else {
                syn.constants.contains(&word.as_str())
            };
            let color = if is_kw {
                Some(KEYWORD)
            } else if is_const {
                Some(NUMBER)
            } else if lang == Lang::Rust && chars.get(j) == Some(&'!') && chars.get(j + 1) != Some(&'=') {
                out.push(word, Some(ATTR));
                out.push("!", Some(ATTR));
                i = j + 1;
                continue;
            } else if lang == Lang::Css && next == Some(':') {
                Some(FUNC)
            } else if next == Some('(') {
                Some(FUNC)
            } else if syn.caps_are_types && word.chars().next().is_some_and(char::is_uppercase) {
                Some(TYPE)
            } else {
                None
            };
            out.push(word, color);
            i = j;
            continue;
        }
        out.push(c.to_string(), None);
        i += 1;
    }
    out.spans
}

/// Rust's `'` starts a char literal ('a', '\n', '\u{1F600}') or a lifetime ('a).
fn rust_char_literal(rest: &[char]) -> bool {
    match rest.get(1) {
        Some('\\') => true,
        Some(_) => rest.get(2) == Some(&'\''),
        None => false,
    }
}

fn markup(chars: &[char], mut i: usize, out: &mut Out, state: &mut State) {
    while i < chars.len() {
        let rest = &chars[i..];
        if starts(rest, "<!--") {
            match find(chars, i + 4, "-->") {
                Some(end) => {
                    out.push(collect(chars, i, end + 3), Some(COMMENT));
                    i = end + 3;
                    continue;
                }
                None => {
                    out.push(collect(chars, i, chars.len()), Some(COMMENT));
                    state.open = Some(Open::Comment("-->"));
                    return;
                }
            }
        }
        if chars[i] == '<' && chars.get(i + 1).is_some_and(|c| c.is_alphabetic() || *c == '/' || *c == '!' || *c == '?') {
            // Tag name.
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_alphanumeric() || matches!(chars[j], '/' | '!' | '?' | '-' | ':' | '.')) {
                j += 1;
            }
            out.push(collect(chars, i, j), Some(TAG));
            i = j;
            // Attributes up to '>'.
            while i < chars.len() && chars[i] != '>' {
                let c = chars[i];
                if c == '"' || c == '\'' {
                    let end = (i + 1..chars.len()).find(|&k| chars[k] == c).map(|k| k + 1).unwrap_or(chars.len());
                    out.push(collect(chars, i, end), Some(STRING));
                    i = end;
                } else if c.is_alphabetic() || c == '_' || c == '@' || c == ':' {
                    let mut k = i + 1;
                    while k < chars.len() && (chars[k].is_alphanumeric() || matches!(chars[k], '-' | '_' | ':' | '.')) {
                        k += 1;
                    }
                    out.push(collect(chars, i, k), Some(ATTR));
                    i = k;
                } else if c == '/' || c == '?' {
                    out.push(c.to_string(), Some(TAG));
                    i += 1;
                } else {
                    out.push(c.to_string(), None);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push(">", Some(TAG));
                i += 1;
            }
            continue;
        }
        if chars[i] == '&' {
            if let Some(end) = (i + 1..chars.len().min(i + 10)).find(|&k| chars[k] == ';') {
                out.push(collect(chars, i, end + 1), Some(NUMBER));
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i].to_string(), None);
        i += 1;
    }
}

fn diff_line(text: &str) -> Vec<Span> {
    let style = if text.starts_with("+++") || text.starts_with("---") {
        Style::new().fg(CODE).bold()
    } else if text.starts_with('+') {
        Style::new().fg(crate::style::ADD_FG)
    } else if text.starts_with('-') {
        Style::new().fg(crate::style::DEL_FG)
    } else if text.starts_with("@@") {
        Style::new().fg(ATTR)
    } else {
        Style::new().fg(CODE)
    };
    vec![Span::styled(text, style)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(spans: &[Span]) -> Vec<(String, Option<Rgb>)> {
        spans.iter().map(|s| (s.text.clone(), s.style.fg)).collect()
    }

    fn color_of(spans: &[Span], text: &str) -> Option<Rgb> {
        spans.iter().find(|s| s.text.contains(text)).and_then(|s| s.style.fg)
    }

    #[test]
    fn rust_tokens() {
        let mut st = State::default();
        let spans = line("pub fn main() -> Result<(), Error> { println!(\"hi {}\", 42); } // done", Lang::Rust, &mut st);
        assert_eq!(color_of(&spans, "pub"), Some(KEYWORD));
        assert_eq!(color_of(&spans, "main"), Some(FUNC));
        assert_eq!(color_of(&spans, "Result"), Some(TYPE));
        assert_eq!(color_of(&spans, "println"), Some(ATTR));
        assert_eq!(color_of(&spans, "\"hi {}\""), Some(STRING));
        assert_eq!(color_of(&spans, "42"), Some(NUMBER));
        assert_eq!(color_of(&spans, "// done"), Some(COMMENT));
        let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert!(plain.starts_with("pub fn main()"));
        let spans = line("fn f<'a>(c: char) { let x = 'z'; }", Lang::Rust, &mut st);
        assert_eq!(color_of(&spans, "'a"), Some(KEYWORD));
        assert_eq!(color_of(&spans, "'z'"), Some(STRING));
    }

    #[test]
    fn block_comments_and_strings_span_lines() {
        let mut st = State::default();
        line("let a = 1; /* start", Lang::Rust, &mut st);
        assert_eq!(st.open, Some(Open::Comment("*/")));
        let spans = line("still comment */ let b", Lang::Rust, &mut st);
        assert_eq!(spans[0].style.fg, Some(COMMENT));
        assert_eq!(color_of(&spans, "let"), Some(KEYWORD));
        assert_eq!(st.open, None);
        let mut st = State::default();
        line("doc = \"\"\"first", Lang::Python, &mut st);
        let spans = line("second\"\"\" + x", Lang::Python, &mut st);
        assert_eq!(spans[0].style.fg, Some(STRING));
        assert_eq!(st.open, None);
    }

    #[test]
    fn config_and_data_languages() {
        let mut st = State::default();
        let spans = line(r#"{"name": "serika", "n": 3, "ok": true}"#, Lang::Json, &mut st);
        assert_eq!(color_of(&spans, "\"name\""), Some(FUNC));
        assert_eq!(color_of(&spans, "\"serika\""), Some(STRING));
        assert_eq!(color_of(&spans, "true"), Some(NUMBER));
        let spans = line("version = \"0.2\" # pinned", Lang::Toml, &mut st);
        assert_eq!(color_of(&spans, "version"), Some(FUNC));
        assert_eq!(color_of(&spans, "# pinned"), Some(COMMENT));
        let spans = line("  - name: build", Lang::Yaml, &mut st);
        assert_eq!(color_of(&spans, "name"), Some(FUNC));
        let spans = line("echo \"$HOME\" # note", Lang::Shell, &mut st);
        assert_eq!(color_of(&spans, "echo"), Some(KEYWORD));
        assert_eq!(color_of(&spans, "# note"), Some(COMMENT));
        let spans = line("SELECT id FROM users -- all", Lang::Sql, &mut st);
        assert_eq!(color_of(&spans, "SELECT"), Some(KEYWORD));
        assert_eq!(color_of(&spans, "-- all"), Some(COMMENT));
    }

    #[test]
    fn markup_and_diff() {
        let mut st = State::default();
        let spans = line(r#"<div class="a">hi</div>"#, Lang::Markup, &mut st);
        assert_eq!(color_of(&spans, "<div"), Some(TAG));
        assert_eq!(color_of(&spans, "class"), Some(ATTR));
        assert_eq!(color_of(&spans, "\"a\""), Some(STRING));
        let c = colors(&line("+added", Lang::Diff, &mut st));
        assert_eq!(c[0].1, Some(crate::style::ADD_FG));
    }

    #[test]
    fn languages_from_names() {
        assert_eq!(lang("rust,ignore"), Lang::Rust);
        assert_eq!(lang("TypeScript"), Lang::Js);
        assert_eq!(lang("unknown"), Lang::Plain);
        assert_eq!(lang("PS1"), Lang::PowerShell);
    }
}
