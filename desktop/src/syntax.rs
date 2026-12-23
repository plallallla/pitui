//! Hand-written syntax colouring for the diff viewer.
//!
//! `language` maps a path to a [`Language`] by extension and
//! [`Language::highlight`] turns the lines of a hunk into coloured runs. A
//! syntect spike was rejected over binary size, RSS and startup cost, so this
//! is a plain tokenizer: a keyword set per language plus lexical rules for
//! comments, strings and numbers. It is wrong in places a parser would not be,
//! and cheap enough to run on every painted row.
//!
//! Limits worth knowing before relying on it:
//! - spelling is all it sees, so the same word is coloured the same everywhere;
//! - highlighting starts at the first line passed in, so a block comment or
//!   multi-line string opened above the hunk is not recognised;
//! - only block comments, triple quotes, backticks, HTML comments and tags and
//!   Markdown fences carry over a line break, so an unclosed `"…"`, `'…'` or
//!   `r"…"` ends with its line;
//! - regex literals, heredocs, interpolation, preprocessor directives and
//!   Ruby symbols are plain text;
//! - SQL words match case-insensitively, every other language is exact;
//! - Markdown colours fenced code blocks only, HTML tags and attributes only,
//!   CSS comments, strings, numbers and `#hex` colours only.

/// Languages the tokenizer knows, chosen by file extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Java,
    Kotlin,
    Swift,
    C,
    Cpp,
    Ruby,
    Shell,
    Toml,
    Yaml,
    Json,
    Html,
    Css,
    Sql,
    Markdown,
}

/// The colour group of a run of text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Constant,
    Punctuation,
}

/// A coloured run inside one line, as byte offsets into the line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub scope: Scope,
}

/// The language of a file path by its extension (case-insensitive); `None` for
/// unknown extensions and for files with no extension.
pub fn language(path: &str) -> Option<Language> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, ext) = name.rsplit_once('.')?;
    // A bare dotfile such as `.gitignore` has a name and no extension.
    if stem.is_empty() {
        return None;
    }
    EXTENSIONS
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(ext))
        .map(|(_, lang)| *lang)
}

/// Extensions in lower case; lookups ignore case so `MAIN.RS` still resolves.
const EXTENSIONS: &[(&str, Language)] = &[
    ("rs", Language::Rust),
    ("ts", Language::TypeScript),
    ("tsx", Language::TypeScript),
    ("jsx", Language::TypeScript),
    ("js", Language::JavaScript),
    ("mjs", Language::JavaScript),
    ("cjs", Language::JavaScript),
    ("py", Language::Python),
    ("go", Language::Go),
    ("java", Language::Java),
    ("kt", Language::Kotlin),
    ("kts", Language::Kotlin),
    ("swift", Language::Swift),
    ("c", Language::C),
    ("h", Language::C),
    ("cpp", Language::Cpp),
    ("cxx", Language::Cpp),
    ("cc", Language::Cpp),
    ("hpp", Language::Cpp),
    ("hh", Language::Cpp),
    ("hxx", Language::Cpp),
    ("rb", Language::Ruby),
    ("sh", Language::Shell),
    ("bash", Language::Shell),
    ("zsh", Language::Shell),
    ("toml", Language::Toml),
    ("yaml", Language::Yaml),
    ("yml", Language::Yaml),
    ("json", Language::Json),
    ("html", Language::Html),
    ("htm", Language::Html),
    ("vue", Language::Html),
    ("css", Language::Css),
    ("sql", Language::Sql),
    ("md", Language::Markdown),
    ("markdown", Language::Markdown),
];

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "union", "unsafe",
    "use", "where", "while",
];
const RUST_TYPES: &[&str] = &[
    "bool", "char", "str", "String", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16",
    "u32", "u64", "u128", "usize", "f32", "f64", "Vec", "Option", "Result", "Box", "HashMap",
    "HashSet", "BTreeMap", "BTreeSet", "Rc", "Arc", "Mutex", "Path", "PathBuf", "Cow",
];

const TS_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "infer",
    "instanceof",
    "interface",
    "keyof",
    "let",
    "namespace",
    "new",
    "of",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "type",
    "typeof",
    "var",
    "while",
    "with",
    "yield",
];
const JS_KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "from",
    "function",
    "get",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "of",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "while",
    "with",
    "yield",
];
const TS_TYPES: &[&str] = &[
    "string", "number", "boolean", "any", "never", "void", "unknown", "object", "symbol",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];
const PYTHON_TYPES: &[&str] = &[
    "int",
    "float",
    "complex",
    "str",
    "bool",
    "list",
    "tuple",
    "dict",
    "set",
    "frozenset",
    "bytes",
    "bytearray",
    "object",
    "self",
    "cls",
];

const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];
const GO_TYPES: &[&str] = &[
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "string",
    "bool",
    "byte",
    "rune",
    "error",
    "complex64",
    "complex128",
    "float32",
    "float64",
    "any",
];

const JAVA_KEYWORDS: &[&str] = &[
    "abstract",
    "assert",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "float",
    "for",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "package",
    "private",
    "protected",
    "public",
    "record",
    "return",
    "sealed",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "var",
    "void",
    "volatile",
    "while",
    "yield",
];
const JAVA_TYPES: &[&str] = &[
    "boolean", "byte", "char", "String", "Object", "Integer", "Long", "Double", "Float", "List",
    "Map", "Set", "Optional", "Stream",
];

const KOTLIN_KEYWORDS: &[&str] = &[
    "as",
    "break",
    "by",
    "class",
    "companion",
    "constructor",
    "continue",
    "crossinline",
    "data",
    "do",
    "else",
    "enum",
    "external",
    "fun",
    "for",
    "get",
    "if",
    "import",
    "in",
    "init",
    "inline",
    "inner",
    "infix",
    "interface",
    "is",
    "lateinit",
    "object",
    "open",
    "operator",
    "out",
    "override",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "set",
    "super",
    "suspend",
    "tailrec",
    "this",
    "typealias",
    "val",
    "var",
    "vararg",
    "when",
    "where",
    "while",
];
const KOTLIN_TYPES: &[&str] = &[
    "Int", "Long", "Short", "Byte", "Double", "Float", "Boolean", "Char", "String", "Unit", "Any",
    "Nothing", "Array", "List", "Map", "Set",
];

const SWIFT_KEYWORDS: &[&str] = &[
    "associatedtype",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "continue",
    "default",
    "defer",
    "do",
    "else",
    "enum",
    "extension",
    "fallthrough",
    "fileprivate",
    "for",
    "func",
    "guard",
    "if",
    "import",
    "in",
    "infix",
    "init",
    "inout",
    "internal",
    "is",
    "let",
    "operator",
    "private",
    "protocol",
    "public",
    "repeat",
    "rethrows",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "subscript",
    "switch",
    "throw",
    "throws",
    "try",
    "typealias",
    "var",
    "where",
    "while",
    "some",
    "any",
];
const SWIFT_TYPES: &[&str] = &[
    "Int",
    "Int32",
    "Int64",
    "UInt",
    "Double",
    "Float",
    "Bool",
    "String",
    "Character",
    "Array",
    "Dictionary",
    "Set",
    "Optional",
    "Void",
];

const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern", "for",
    "goto", "if", "inline", "register", "restrict", "return", "sizeof", "static", "struct",
    "switch", "typedef", "union", "volatile", "while",
];
const C_TYPES: &[&str] = &[
    "int",
    "char",
    "void",
    "long",
    "short",
    "unsigned",
    "signed",
    "bool",
    "float",
    "double",
    "size_t",
    "ptrdiff_t",
    "FILE",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
];

const CPP_KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "auto",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "consteval",
    "constexpr",
    "constinit",
    "const_cast",
    "continue",
    "decltype",
    "default",
    "delete",
    "do",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "final",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "operator",
    "override",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "return",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "try",
    "typedef",
    "typename",
    "union",
    "using",
    "virtual",
    "volatile",
    "while",
];
const CPP_TYPES: &[&str] = &[
    "int",
    "char",
    "void",
    "long",
    "short",
    "unsigned",
    "signed",
    "bool",
    "float",
    "double",
    "size_t",
    "ptrdiff_t",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "std",
    "string",
    "vector",
    "map",
    "set",
    "unique_ptr",
    "shared_ptr",
];

const RUBY_KEYWORDS: &[&str] = &[
    "alias",
    "begin",
    "break",
    "case",
    "class",
    "def",
    "defined?",
    "do",
    "else",
    "elsif",
    "end",
    "ensure",
    "for",
    "if",
    "in",
    "module",
    "next",
    "not",
    "or",
    "redo",
    "rescue",
    "retry",
    "return",
    "self",
    "super",
    "then",
    "undef",
    "unless",
    "until",
    "when",
    "while",
    "yield",
    "__method__",
];
const RUBY_TYPES: &[&str] = &[
    "String", "Integer", "Float", "Array", "Hash", "Symbol", "Object", "Module", "Proc", "Range",
];

const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "return", "exit", "local", "export", "readonly", "declare",
    "typeset", "unset", "shift", "source", "alias", "set", "trap", "time", "coproc",
];
const SHELL_TYPES: &[&str] = &[];

const TOML_KEYWORDS: &[&str] = &[];
const TOML_TYPES: &[&str] = &[];

const YAML_KEYWORDS: &[&str] = &[];
const YAML_TYPES: &[&str] = &[];

const JSON_KEYWORDS: &[&str] = &[];
const JSON_TYPES: &[&str] = &[];

const CSS_KEYWORDS: &[&str] = &[
    "important",
    "media",
    "import",
    "keyframes",
    "supports",
    "font-face",
];
const CSS_TYPES: &[&str] = &[];

/// HTML and Markdown have no word sets; their scanners read structure instead.
const HTML_KEYWORDS: &[&str] = &[];
const HTML_TYPES: &[&str] = &[];
const HTML_CONSTANTS: &[&str] = &[];

const SQL_KEYWORDS: &[&str] = &[
    "add",
    "all",
    "alter",
    "and",
    "as",
    "asc",
    "begin",
    "between",
    "by",
    "case",
    "check",
    "column",
    "commit",
    "create",
    "cross",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "from",
    "full",
    "group",
    "having",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "left",
    "like",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "primary",
    "references",
    "right",
    "rollback",
    "select",
    "set",
    "table",
    "then",
    "union",
    "unique",
    "update",
    "values",
    "view",
    "when",
    "where",
    "with",
];
const SQL_TYPES: &[&str] = &[
    "int",
    "integer",
    "bigint",
    "smallint",
    "serial",
    "text",
    "varchar",
    "char",
    "bool",
    "boolean",
    "date",
    "timestamp",
    "timestamptz",
    "numeric",
    "decimal",
    "real",
    "double",
    "precision",
    "float",
    "bytea",
    "json",
    "jsonb",
    "uuid",
];

/// Literal values, coloured as constants rather than keywords in every
/// language so that `true` reads the same in Rust and in Go.
const BOOLEANS: &[&str] = &["true", "false"];
const RUST_CONSTANTS: &[&str] = BOOLEANS;
const TS_CONSTANTS: &[&str] = &["true", "false", "null", "undefined"];
const PYTHON_CONSTANTS: &[&str] = &["True", "False", "None"];
const GO_CONSTANTS: &[&str] = &["true", "false", "nil", "iota"];
const JAVA_CONSTANTS: &[&str] = &["true", "false", "null"];
const KOTLIN_CONSTANTS: &[&str] = &["true", "false", "null"];
const SWIFT_CONSTANTS: &[&str] = &["true", "false", "nil"];
const C_CONSTANTS: &[&str] = &["NULL", "TRUE", "FALSE"];
const CPP_CONSTANTS: &[&str] = &["nullptr", "NULL", "true", "false"];
const RUBY_CONSTANTS: &[&str] = &["nil", "true", "false"];
const SHELL_CONSTANTS: &[&str] = &[];
const TOML_CONSTANTS: &[&str] = &["true", "false", "inf", "nan"];
const YAML_CONSTANTS: &[&str] = &["true", "false", "null", "yes", "no", "on", "off", "~"];
const JSON_CONSTANTS: &[&str] = &["true", "false", "null"];
const CSS_CONSTANTS: &[&str] = &[];
const SQL_CONSTANTS: &[&str] = &["null"];

/// `/* … */` comments, which only Rust nests.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Block {
    None,
    Flat,
    Nesting,
}

/// The lexical rules of one language; the word sets live in their own tables.
#[derive(Clone, Copy)]
struct Rules {
    /// Line comment prefix, empty where the language has none.
    line_comment: &'static str,
    block: Block,
    /// `'…'` literals exist and take backslash escapes.
    single: bool,
    single_escapes: bool,
    /// `'` before a bare identifier is a lifetime, not a literal.
    lifetimes: bool,
    /// `"""…"""` and `'''…'''` span lines.
    triple: bool,
    /// Backtick literals span lines.
    backtick: bool,
    backtick_escapes: bool,
    /// `r"…"`, `r#"…"#` and `b"…"`.
    raw: bool,
    /// `#` comments need whitespace before them and quotes only open a scalar.
    yaml: bool,
    /// `#fff` is a colour, numbers carry a unit.
    css: bool,
    /// A leading capital marks a type outside of a call.
    pascal_types: bool,
    /// Words match ignoring case.
    fold_case: bool,
}

impl Rules {
    /// The C family: `//` and `/* */`, both quote styles, backslash escapes.
    const C_LIKE: Rules = Rules {
        line_comment: "//",
        block: Block::Flat,
        single: true,
        single_escapes: true,
        lifetimes: false,
        triple: false,
        backtick: false,
        backtick_escapes: false,
        raw: false,
        yaml: false,
        css: false,
        pascal_types: false,
        fold_case: false,
    };

    /// Only punctuation and literals: JSON.
    const PLAIN: Rules = Rules {
        line_comment: "",
        block: Block::None,
        single: false,
        single_escapes: false,
        lifetimes: false,
        triple: false,
        backtick: false,
        backtick_escapes: false,
        raw: false,
        yaml: false,
        css: false,
        pascal_types: false,
        fold_case: false,
    };
}

impl Language {
    /// Highlights `lines` together, so a block comment or a multi-line string
    /// opened on an earlier line continues onto the later ones. Returns one
    /// vector per line, holding only the coloured runs in order; plain text is
    /// everything not covered. Offsets are bytes into the line, every span has
    /// start < end on char boundaries, spans never overlap.
    pub fn highlight(&self, lines: &[&str]) -> Vec<Vec<Span>> {
        let mut carry = Carry::None;
        lines
            .iter()
            .map(|line| {
                let mut scan = Scan::new(*self, line, carry);
                scan.run();
                carry = scan.carry;
                scan.spans
            })
            .collect()
    }

    fn rules(self) -> Rules {
        match self {
            Self::Rust => Rules {
                block: Block::Nesting,
                lifetimes: true,
                raw: true,
                pascal_types: true,
                ..Rules::C_LIKE
            },
            Self::TypeScript | Self::JavaScript => Rules {
                backtick: true,
                backtick_escapes: true,
                pascal_types: self == Self::TypeScript,
                ..Rules::C_LIKE
            },
            Self::Python => Rules {
                line_comment: "#",
                block: Block::None,
                single_escapes: false,
                triple: true,
                pascal_types: true,
                ..Rules::C_LIKE
            },
            Self::Go => Rules {
                backtick: true,
                pascal_types: true,
                ..Rules::C_LIKE
            },
            Self::Java | Self::C | Self::Cpp => Rules::C_LIKE,
            Self::Kotlin | Self::Swift => Rules {
                pascal_types: true,
                ..Rules::C_LIKE
            },
            Self::Ruby => Rules {
                line_comment: "#",
                block: Block::None,
                ..Rules::C_LIKE
            },
            Self::Shell => Rules {
                line_comment: "#",
                block: Block::None,
                single_escapes: false,
                ..Rules::C_LIKE
            },
            Self::Toml => Rules {
                line_comment: "#",
                block: Block::None,
                single: false,
                ..Rules::C_LIKE
            },
            Self::Yaml => Rules {
                line_comment: "#",
                block: Block::None,
                single_escapes: false,
                yaml: true,
                ..Rules::C_LIKE
            },
            Self::Json => Rules::PLAIN,
            Self::Css => Rules {
                block: Block::Flat,
                single: true,
                single_escapes: false,
                css: true,
                ..Rules::PLAIN
            },
            Self::Sql => Rules {
                line_comment: "--",
                block: Block::Flat,
                single_escapes: false,
                fold_case: true,
                ..Rules::PLAIN
            },
            Self::Html | Self::Markdown => Rules::PLAIN,
        }
    }

    fn words(
        self,
    ) -> (
        &'static [&'static str],
        &'static [&'static str],
        &'static [&'static str],
    ) {
        let (keywords, types, constants) = match self {
            Self::Rust => (RUST_KEYWORDS, RUST_TYPES, RUST_CONSTANTS),
            Self::TypeScript => (TS_KEYWORDS, TS_TYPES, TS_CONSTANTS),
            Self::JavaScript => (JS_KEYWORDS, TS_TYPES, TS_CONSTANTS),
            Self::Python => (PYTHON_KEYWORDS, PYTHON_TYPES, PYTHON_CONSTANTS),
            Self::Go => (GO_KEYWORDS, GO_TYPES, GO_CONSTANTS),
            Self::Java => (JAVA_KEYWORDS, JAVA_TYPES, JAVA_CONSTANTS),
            Self::Kotlin => (KOTLIN_KEYWORDS, KOTLIN_TYPES, KOTLIN_CONSTANTS),
            Self::Swift => (SWIFT_KEYWORDS, SWIFT_TYPES, SWIFT_CONSTANTS),
            Self::C => (C_KEYWORDS, C_TYPES, C_CONSTANTS),
            Self::Cpp => (CPP_KEYWORDS, CPP_TYPES, CPP_CONSTANTS),
            Self::Ruby => (RUBY_KEYWORDS, RUBY_TYPES, RUBY_CONSTANTS),
            Self::Shell => (SHELL_KEYWORDS, SHELL_TYPES, SHELL_CONSTANTS),
            Self::Toml => (TOML_KEYWORDS, TOML_TYPES, TOML_CONSTANTS),
            Self::Yaml => (YAML_KEYWORDS, YAML_TYPES, YAML_CONSTANTS),
            Self::Json => (JSON_KEYWORDS, JSON_TYPES, JSON_CONSTANTS),
            Self::Css => (CSS_KEYWORDS, CSS_TYPES, CSS_CONSTANTS),
            Self::Sql => (SQL_KEYWORDS, SQL_TYPES, SQL_CONSTANTS),
            Self::Html | Self::Markdown => (HTML_KEYWORDS, HTML_TYPES, HTML_CONSTANTS),
        };
        (keywords, types, constants)
    }
}

/// What an unfinished construct leaves for the next line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Carry {
    None,
    /// Open `/*`, with its nesting depth.
    Block(usize),
    /// Open `"""` or `'''`, holding the quote.
    Triple(char),
    Backtick,
    /// Open `<!--` in HTML.
    HtmlComment,
    /// Inside an HTML tag, before its `>`.
    Tag,
    /// Inside a fenced code block, holding the fence and how long it was.
    Fence(char, usize),
}

/// One line under scan, continuing whatever the line above left open.
struct Scan<'a> {
    lang: Language,
    rules: Rules,
    line: &'a str,
    /// The line as `(byte offset, char)`, indexed for lookahead.
    chars: Vec<(usize, char)>,
    at: usize,
    spans: Vec<Span>,
    carry: Carry,
}

impl<'a> Scan<'a> {
    fn new(lang: Language, line: &'a str, carry: Carry) -> Self {
        Self {
            lang,
            rules: lang.rules(),
            line,
            chars: line.char_indices().collect(),
            at: 0,
            spans: Vec::new(),
            carry,
        }
    }

    fn run(&mut self) {
        if self.lang == Language::Html {
            self.html();
        } else if self.lang == Language::Markdown {
            self.markdown();
        } else {
            while let Some(&(start, c)) = self.chars.get(self.at) {
                match self.carry {
                    Carry::None => self.token(start, c),
                    Carry::Block(depth) => self.block_comment(start, depth),
                    Carry::Triple(quote) => self.delimited(start, quote, 3),
                    Carry::Backtick => self.delimited(start, '`', 1),
                    Carry::HtmlComment | Carry::Tag | Carry::Fence(..) => self.carry = Carry::None,
                }
            }
        }
    }

    /// Byte offset of the next char, or the end of the line.
    fn offset(&self) -> usize {
        self.chars
            .get(self.at)
            .map_or(self.line.len(), |(offset, _)| *offset)
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).map(|(_, c)| *c)
    }

    fn starts_with(&self, pattern: &str) -> bool {
        let mut rest = self.chars[self.at..].iter().map(|(_, c)| *c);
        pattern
            .chars()
            .all(|expected| rest.next() == Some(expected))
    }

    /// Records a run, merging it into the previous one when they touch.
    fn push(&mut self, start: usize, end: usize, scope: Scope) {
        if start >= end {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.scope == scope
            && last.end == start
        {
            last.end = end;
            return;
        }
        self.spans.push(Span { start, end, scope });
    }

    /// Scans the plain text between the constructs that carry over lines.
    fn token(&mut self, start: usize, c: char) {
        let rules = self.rules;
        if !rules.line_comment.is_empty()
            && self.starts_with(rules.line_comment)
            && (!rules.yaml || self.after_space())
        {
            self.at = self.chars.len();
            self.push(start, self.offset(), Scope::Comment);
            return;
        }
        if rules.block != Block::None && self.starts_with("/*") {
            self.at += 2;
            self.block_comment(start, 1);
            return;
        }
        let quoted = !rules.yaml || self.scalar_start();
        match c {
            '"' if rules.triple && quoted && self.starts_with("\"\"\"") => {
                self.at += 3;
                self.delimited(start, '"', 3);
            }
            '"' if quoted => {
                self.at += 1;
                self.quoted(start, '"');
            }
            '\'' if rules.triple && quoted && self.starts_with("'''") => {
                self.at += 3;
                self.delimited(start, '\'', 3);
            }
            '\'' if rules.single && quoted => {
                if rules.lifetimes && self.lifetime_at() {
                    self.at += 1;
                    while self.peek(0).is_some_and(is_ident) {
                        self.at += 1;
                    }
                } else {
                    self.at += 1;
                    self.quoted(start, '\'');
                }
            }
            '`' if rules.backtick => {
                self.at += 1;
                self.delimited(start, '`', 1);
            }
            '#' if rules.css && self.hex_color() => {
                self.at += 1;
                while self.peek(0).is_some_and(|d| d.is_ascii_hexdigit()) {
                    self.at += 1;
                }
                self.push(start, self.offset(), Scope::Constant);
            }
            _ if c.is_ascii_digit()
                || (c == '.' && self.peek(1).is_some_and(|d| d.is_ascii_digit())) =>
            {
                self.number(start);
            }
            _ if is_ident_start(c) => self.word(start),
            '(' | ')' | '[' | ']' | '{' | '}' => {
                self.at += 1;
                self.push(start, self.offset(), Scope::Punctuation);
            }
            _ => self.at += 1,
        }
    }

    /// A `"…"` or `'…'` literal; one left open ends with its line.
    fn quoted(&mut self, start: usize, quote: char) {
        let escapes = quote == '"' || self.rules.single_escapes;
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if escapes && c == '\\' {
                if self.peek(0).is_some() {
                    self.at += 1;
                }
            } else if c == quote {
                break;
            }
        }
        self.push(start, self.offset(), Scope::String);
    }

    /// A `"""`, `'''` or backtick literal, left open for the next line when it
    /// does not close on this one.
    fn delimited(&mut self, start: usize, quote: char, count: usize) {
        let escapes = quote != '`' || self.rules.backtick_escapes;
        while let Some(c) = self.peek(0) {
            if escapes && c == '\\' {
                self.at += 2;
                continue;
            }
            if c == quote && (0..count).all(|n| self.peek(n) == Some(quote)) {
                self.at += count;
                self.push(start, self.offset(), Scope::String);
                self.carry = Carry::None;
                return;
            }
            self.at += 1;
        }
        self.at = self.chars.len();
        self.push(start, self.offset(), Scope::String);
        self.carry = if quote == '`' {
            Carry::Backtick
        } else {
            Carry::Triple(quote)
        };
    }

    /// An open `/*`; Rust nests, everything else closes at the first `*/`.
    fn block_comment(&mut self, start: usize, depth: usize) {
        let mut depth = depth;
        while let Some(c) = self.peek(0) {
            if self.rules.block == Block::Nesting && self.starts_with("/*") {
                self.at += 2;
                depth += 1;
            } else if c == '*' && self.peek(1) == Some('/') {
                self.at += 2;
                depth -= 1;
                if depth == 0 {
                    self.push(start, self.offset(), Scope::Comment);
                    self.carry = Carry::None;
                    return;
                }
            } else {
                self.at += 1;
            }
        }
        self.push(start, self.offset(), Scope::Comment);
        self.carry = Carry::Block(depth);
    }

    /// `0x1f`, `1_000`, `1.5e-3`, `10px` and the suffixes `1u32` and `2f64`;
    /// the trailing letters are taken whatever the language.
    fn number(&mut self, start: usize) {
        let radix = self.peek(0) == Some('0')
            && self
                .peek(1)
                .is_some_and(|c| matches!(c, 'x' | 'X' | 'o' | 'O' | 'b' | 'B'));
        let mut exponent = false;
        if radix {
            self.at += 2;
        }
        while let Some(c) = self.peek(0) {
            let digits = c.is_ascii_alphanumeric() || c == '_';
            let dot = c == '.' && self.peek(1).is_some_and(|d| d.is_ascii_digit());
            let sign = (c == '+' || c == '-')
                && exponent
                && self.peek(1).is_some_and(|d| d.is_ascii_digit());
            if !digits && !dot && !sign {
                break;
            }
            exponent = !radix && matches!(c, 'e' | 'E');
            self.at += 1;
        }
        if self.rules.css && self.peek(0) == Some('%') {
            self.at += 1;
        }
        self.push(start, self.offset(), Scope::Number);
    }

    fn word(&mut self, start: usize) {
        self.at += 1;
        while self.peek(0).is_some_and(is_ident) {
            self.at += 1;
        }
        let word_end = self.offset();
        let word = &self.line[start..word_end];
        if self.raw_string(start, word) {
            return;
        }
        if let Some(scope) = self.classify(word) {
            self.push(start, word_end, scope);
        }
    }

    /// `r"…"`, `r#"…"#` and `b"…"`: the quote is not an identifier character,
    /// so the word in front of it is the whole prefix.
    fn raw_string(&mut self, start: usize, word: &str) -> bool {
        if !self.rules.raw {
            return false;
        }
        let hashes = match (word, self.peek(0)) {
            ("r" | "br" | "cr", Some('#')) => {
                let mut count = 0;
                while self.peek(count) == Some('#') {
                    count += 1;
                }
                count
            }
            ("r" | "br" | "cr", Some('"')) => 0,
            ("b", Some('"')) => {
                self.at += 1;
                self.quoted(start, '"');
                return true;
            }
            _ => return false,
        };
        self.at += hashes + 1;
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == '"' && (0..hashes).all(|n| self.peek(n) == Some('#')) {
                self.at += hashes;
                break;
            }
        }
        self.push(start, self.offset(), Scope::String);
        true
    }

    /// A word is coloured by its spelling alone: literals first, then keywords
    /// and built-in types, then the call and capital-letter heuristics.
    fn classify(&self, word: &str) -> Option<Scope> {
        let (keywords, types, constants) = self.lang.words();
        let hit = |set: &'static [&'static str]| {
            set.iter().any(|known| match self.rules.fold_case {
                true => known.eq_ignore_ascii_case(word),
                false => *known == word,
            })
        };
        if hit(constants) {
            return Some(Scope::Constant);
        }
        if hit(keywords) {
            return Some(Scope::Keyword);
        }
        if hit(types) {
            return Some(Scope::Type);
        }
        let called = self.peek(0) == Some('(');
        if !called && self.rules.pascal_types && word.chars().next().is_some_and(char::is_uppercase)
        {
            return Some(Scope::Type);
        }
        called.then_some(Scope::Function)
    }

    /// `'a` is a lifetime unless the identifier closes with another `'`, which
    /// makes it a char literal.
    fn lifetime_at(&self) -> bool {
        let mut index = self.at + 1;
        if !self
            .chars
            .get(index)
            .is_some_and(|(_, c)| is_ident_start(*c))
        {
            return false;
        }
        while self.chars.get(index).is_some_and(|(_, c)| is_ident(*c)) {
            index += 1;
        }
        !self.chars.get(index).is_some_and(|(_, c)| *c == '\'')
    }

    /// YAML only lets `#` start a comment after whitespace.
    fn after_space(&self) -> bool {
        self.at == 0 || self.chars[self.at - 1].1.is_whitespace()
    }

    /// YAML quotes only open a scalar: at the start of a line or after an
    /// indicator such as `: `, `- `, `[` or `{`.
    fn scalar_start(&self) -> bool {
        for (_, c) in self.chars[..self.at].iter().rev() {
            match c {
                c if c.is_whitespace() => {}
                ':' | '-' | ',' | '[' | '{' | '|' | '>' | '&' | '*' | '?' | '!' => return true,
                _ => return false,
            }
        }
        true
    }

    /// `#fff`, `#ffff`, `#ffffff` or `#ffffffff` in CSS.
    fn hex_color(&self) -> bool {
        let mut count = 0;
        while self.peek(count + 1).is_some_and(|c| c.is_ascii_hexdigit()) {
            count += 1;
        }
        matches!(count, 3 | 4 | 6 | 8)
    }

    /// Runs to a terminator spanning several chars, or to the end of the line
    /// leaving the construct open.
    fn until(&mut self, start: usize, terminator: &str, scope: Scope, open: Carry) {
        while !self.starts_with(terminator) {
            if self.peek(0).is_none() {
                self.push(start, self.offset(), scope);
                self.carry = open;
                return;
            }
            self.at += 1;
        }
        self.at += terminator.chars().count();
        self.push(start, self.offset(), scope);
        self.carry = Carry::None;
    }

    /// HTML outside a tag is plain text; a tag carries its name as a keyword
    /// and its attributes as types.
    fn html(&mut self) {
        while let Some(&(start, c)) = self.chars.get(self.at) {
            match self.carry {
                Carry::HtmlComment => self.until(start, "-->", Scope::Comment, Carry::HtmlComment),
                Carry::Tag => self.attribute(start, c),
                Carry::None if self.starts_with("<!--") => self.carry = Carry::HtmlComment,
                Carry::None if c == '<' && self.tag_opens() => {
                    self.at += 1;
                    while self.peek(0).is_some_and(|d| matches!(d, '/' | '!' | '?')) {
                        self.at += 1;
                    }
                    let name = self.offset();
                    while self.peek(0).is_some_and(is_ident) {
                        self.at += 1;
                    }
                    self.push(name, self.offset(), Scope::Keyword);
                    self.carry = Carry::Tag;
                }
                Carry::None => self.at += 1,
                Carry::Block(_) | Carry::Triple(_) | Carry::Backtick | Carry::Fence(..) => {
                    self.carry = Carry::None;
                }
            }
        }
    }

    fn tag_opens(&self) -> bool {
        self.peek(1)
            .is_some_and(|d| d == '/' || d == '!' || d == '?' || is_ident_start(d))
    }

    /// Inside a tag: attribute names are types, quoted values strings.
    fn attribute(&mut self, start: usize, c: char) {
        if c == '>' {
            self.at += 1;
            self.carry = Carry::None;
        } else if c == '"' || c == '\'' {
            self.at += 1;
            self.quoted(start, c);
        } else if is_ident_start(c) {
            while self.peek(0).is_some_and(is_ident) {
                self.at += 1;
            }
            self.push(start, self.offset(), Scope::Type);
        } else {
            self.at += 1;
        }
    }

    /// Markdown keeps prose plain; a fenced block and both of its fence lines
    /// are one string.
    fn markdown(&mut self) {
        let trimmed = self.line.trim_start();
        let mut run = trimmed.chars();
        let opened = match run.next() {
            Some(c @ ('`' | '~')) => Some((c, 1 + run.take_while(|next| *next == c).count())),
            _ => None,
        };
        let rest = opened.map_or("", |(c, len)| &trimmed[len * c.len_utf8()..]);
        let whole = Span {
            start: 0,
            end: self.line.len(),
            scope: Scope::String,
        };
        match (self.carry, opened) {
            (Carry::Fence(open, len), Some((c, closed)))
                if c == open && closed >= len && rest.trim().is_empty() =>
            {
                self.spans.push(whole);
                self.carry = Carry::None;
            }
            (Carry::Fence(..), _) => self.spans.push(whole),
            (_, Some((c, len))) => {
                self.spans.push(whole);
                self.carry = Carry::Fence(c, len);
            }
            (_, None) => {}
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphabetic()
}

fn is_ident(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::Scope::{self, Comment, Constant, Function, Keyword, Number, Punctuation, Type};
    use super::{Language, Span, language};

    const EVERY: [Language; 19] = [
        Language::Rust,
        Language::TypeScript,
        Language::JavaScript,
        Language::Python,
        Language::Go,
        Language::Java,
        Language::Kotlin,
        Language::Swift,
        Language::C,
        Language::Cpp,
        Language::Ruby,
        Language::Shell,
        Language::Toml,
        Language::Yaml,
        Language::Json,
        Language::Html,
        Language::Css,
        Language::Sql,
        Language::Markdown,
    ];

    /// One line's spans as `(start, end, scope)`, which reads better in a test.
    fn one(lang: Language, line: &str) -> Vec<(usize, usize, Scope)> {
        lang.highlight(&[line])
            .remove(0)
            .into_iter()
            .map(|span| (span.start, span.end, span.scope))
            .collect()
    }

    fn all(lang: Language, lines: &[&str]) -> Vec<Vec<(usize, usize, Scope)>> {
        lang.highlight(lines)
            .iter()
            .map(|spans| {
                spans
                    .iter()
                    .map(|span| (span.start, span.end, span.scope))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn extensions_of_the_c_family() {
        for (path, lang) in [
            ("main.rs", Language::Rust),
            ("main.ts", Language::TypeScript),
            ("main.tsx", Language::TypeScript),
            ("main.jsx", Language::TypeScript),
            ("main.js", Language::JavaScript),
            ("main.mjs", Language::JavaScript),
            ("main.cjs", Language::JavaScript),
            ("main.c", Language::C),
            ("main.h", Language::C),
            ("main.cpp", Language::Cpp),
            ("main.cxx", Language::Cpp),
            ("main.cc", Language::Cpp),
            ("main.hpp", Language::Cpp),
            ("main.hh", Language::Cpp),
            ("main.hxx", Language::Cpp),
            ("main.java", Language::Java),
            ("main.kt", Language::Kotlin),
            ("main.kts", Language::Kotlin),
            ("main.swift", Language::Swift),
            ("main.go", Language::Go),
        ] {
            assert_eq!(language(path), Some(lang), "{path}");
        }
    }

    #[test]
    fn extensions_of_scripts_and_data() {
        for (path, lang) in [
            ("script.py", Language::Python),
            ("script.rb", Language::Ruby),
            ("script.sh", Language::Shell),
            ("script.bash", Language::Shell),
            ("script.zsh", Language::Shell),
            ("Cargo.toml", Language::Toml),
            ("ci.yaml", Language::Yaml),
            ("ci.yml", Language::Yaml),
            ("pkg.json", Language::Json),
            ("index.html", Language::Html),
            ("index.htm", Language::Html),
            ("app.vue", Language::Html),
            ("style.css", Language::Css),
            ("query.sql", Language::Sql),
            ("README.md", Language::Markdown),
            ("README.markdown", Language::Markdown),
        ] {
            assert_eq!(language(path), Some(lang), "{path}");
        }
    }

    #[test]
    fn extensions_ignore_case_and_take_the_file_name() {
        assert_eq!(language("MAIN.RS"), Some(Language::Rust));
        assert_eq!(language("src/App.TSX"), Some(Language::TypeScript));
        assert_eq!(language("crates/desktop/src/main.rs"), Some(Language::Rust));
        assert_eq!(language("crates\\desktop\\main.rs"), Some(Language::Rust));
    }

    #[test]
    fn unknown_and_bare_paths_have_no_language() {
        assert_eq!(language("Makefile"), None);
        assert_eq!(language("run"), None);
        assert_eq!(language(".gitignore"), None);
        assert_eq!(language(".editorconfig"), None);
        assert_eq!(language("notes.unknown"), None);
        assert_eq!(language("archive.tar.gz"), None);
        assert_eq!(language("trailing."), None);
    }

    #[test]
    fn declaration_files_are_typescript() {
        assert_eq!(language("types/react.d.ts"), Some(Language::TypeScript));
    }

    #[test]
    fn no_lines_and_empty_lines() {
        assert!(Language::Rust.highlight(&[]).is_empty());
        assert_eq!(Language::Rust.highlight(&["", "  "]), vec![vec![], vec![]]);
    }

    #[test]
    fn a_keyword_inside_an_identifier_stays_plain() {
        assert_eq!(
            one(Language::Rust, "let letter = 1;"),
            vec![(0, 3, Keyword), (13, 14, Number)]
        );
        assert_eq!(one(Language::Python, "klass = 1"), vec![(8, 9, Number)]);
    }

    #[test]
    fn double_quoted_strings_keep_their_escapes() {
        assert_eq!(
            one(Language::Rust, "let s = \"a\\\"b\";"),
            vec![(0, 3, Keyword), (8, 14, Scope::String)]
        );
        assert_eq!(
            one(Language::JavaScript, "call(\"\\\\\", 'x')"),
            vec![
                (0, 4, Function),
                (4, 5, Punctuation),
                (5, 9, Scope::String),
                (11, 14, Scope::String),
                (14, 15, Punctuation)
            ]
        );
    }

    #[test]
    fn rust_lifetimes_are_not_char_literals() {
        assert_eq!(
            one(Language::Rust, "fn f<'a>(x: &'a str) { 'a' }"),
            vec![
                (0, 2, Keyword),
                (8, 9, Punctuation),
                (16, 19, Type),
                (19, 20, Punctuation),
                (21, 22, Punctuation),
                (23, 26, Scope::String),
                (27, 28, Punctuation)
            ]
        );
        assert_eq!(one(Language::Rust, "'static"), vec![]);
        assert_eq!(
            one(Language::Rust, "'a"),
            vec![],
            "a lifetime at the end of a line is still plain"
        );
    }

    #[test]
    fn rust_raw_strings_need_their_own_hashes() {
        assert_eq!(
            one(Language::Rust, "let re = r#\"he said \"hi\"\"#;"),
            vec![(0, 3, Keyword), (9, 26, Scope::String)]
        );
        assert_eq!(
            one(Language::Rust, "let s = r\"a\\b\";"),
            vec![(0, 3, Keyword), (8, 14, Scope::String)]
        );
        assert_eq!(
            one(Language::Rust, "let b = b\"xy\";"),
            vec![(0, 3, Keyword), (8, 13, Scope::String)]
        );
    }

    #[test]
    fn rust_block_comments_nest_across_lines() {
        assert_eq!(
            all(
                Language::Rust,
                &["/* outer", "/* inner", "*/ still outer", "*/ after"]
            ),
            vec![
                vec![(0, 8, Comment)],
                vec![(0, 8, Comment)],
                vec![(0, 14, Comment)],
                vec![(0, 2, Comment)]
            ]
        );
    }

    #[test]
    fn other_block_comments_close_at_the_first_star_slash() {
        assert_eq!(
            all(Language::Go, &["/* outer /* inner", "*/ after"]),
            vec![vec![(0, 17, Comment)], vec![(0, 2, Comment)]]
        );
        assert_eq!(
            all(Language::Css, &["/* outer", "closed */ color: red;"]),
            vec![vec![(0, 8, Comment)], vec![(0, 9, Comment)]]
        );
        assert_eq!(
            all(Language::Sql, &["select /* all", "end */ 1"]),
            vec![
                vec![(0, 6, Keyword), (7, 13, Comment)],
                vec![(0, 6, Comment), (7, 8, Number)]
            ]
        );
    }

    #[test]
    fn comments_and_strings_do_not_nest() {
        assert_eq!(
            one(Language::Rust, "let s = \"// not\";"),
            vec![(0, 3, Keyword), (8, 16, Scope::String)]
        );
        assert_eq!(
            one(Language::Rust, "// \"x\" still comment"),
            vec![(0, 20, Comment)]
        );
        assert_eq!(
            one(Language::Shell, "echo \"# not a comment\""),
            vec![(5, 22, Scope::String)]
        );
    }

    #[test]
    fn line_comments_belong_to_their_language() {
        assert_eq!(
            one(Language::Rust, "let x = 1; // note"),
            vec![(0, 3, Keyword), (8, 9, Number), (11, 18, Comment)]
        );
        assert_eq!(
            one(Language::Python, "x = 1 # note"),
            vec![(4, 5, Number), (6, 12, Comment)]
        );
        assert_eq!(
            one(Language::Sql, "select 1 -- note"),
            vec![(0, 6, Keyword), (7, 8, Number), (9, 16, Comment)]
        );
        assert_eq!(
            one(Language::Json, "{\"a\": \"b\"} // none"),
            vec![
                (0, 1, Punctuation),
                (1, 4, Scope::String),
                (6, 9, Scope::String),
                (9, 10, Punctuation)
            ]
        );
    }

    #[test]
    fn python_triple_quotes_span_lines() {
        assert_eq!(
            all(
                Language::Python,
                &["def f():", "    \"\"\"first", "second\"\"\"", "x = 1"]
            ),
            vec![
                vec![(0, 3, Keyword), (4, 5, Function), (5, 7, Punctuation)],
                vec![(4, 12, Scope::String)],
                vec![(0, 9, Scope::String)],
                vec![(4, 5, Number)]
            ]
        );
        assert_eq!(
            all(Language::Python, &["s = '''a", "b'''"]),
            vec![vec![(4, 8, Scope::String)], vec![(0, 4, Scope::String)]]
        );
    }

    #[test]
    fn an_unclosed_quote_ends_with_its_line() {
        assert_eq!(
            all(Language::Python, &["x = 'abc", "y = 2"]),
            vec![vec![(4, 8, Scope::String)], vec![(4, 5, Number)]]
        );
        assert_eq!(
            all(Language::Rust, &["let s = \"abc", "let t = 1;"]),
            vec![
                vec![(0, 3, Keyword), (8, 12, Scope::String)],
                vec![(0, 3, Keyword), (8, 9, Number)]
            ]
        );
    }

    #[test]
    fn template_literals_and_backticks_span_lines() {
        assert_eq!(
            all(Language::JavaScript, &["const t = `a", "b${x}c`, d = 1;"]),
            vec![
                vec![(0, 5, Keyword), (10, 12, Scope::String)],
                vec![(0, 7, Scope::String), (13, 14, Number)]
            ]
        );
        assert_eq!(
            all(Language::Go, &["var s = `multi", "line`"]),
            vec![
                vec![(0, 3, Keyword), (8, 14, Scope::String)],
                vec![(0, 5, Scope::String)]
            ]
        );
    }

    #[test]
    fn numbers_in_every_notation() {
        assert_eq!(
            one(
                Language::Rust,
                "0x1f 0b1010 0o777 1_000 1.5e-3 2u32 3.0f64 .5 10"
            ),
            vec![
                (0, 4, Number),
                (5, 11, Number),
                (12, 17, Number),
                (18, 23, Number),
                (24, 30, Number),
                (31, 35, Number),
                (36, 42, Number),
                (43, 45, Number),
                (46, 48, Number)
            ]
        );
    }

    #[test]
    fn built_in_types_read_as_types() {
        assert_eq!(
            one(Language::Rust, "let n: u32 = Vec::new();"),
            vec![
                (0, 3, Keyword),
                (7, 10, Type),
                (13, 16, Type),
                (18, 21, Function),
                (21, 23, Punctuation)
            ]
        );
        assert_eq!(
            one(Language::TypeScript, "let n: number = 1;"),
            vec![(0, 3, Keyword), (7, 13, Type), (16, 17, Number)]
        );
        assert_eq!(
            one(Language::Go, "var b byte"),
            vec![(0, 3, Keyword), (6, 10, Type)]
        );
        assert_eq!(
            one(Language::C, "unsigned long x;"),
            vec![(0, 8, Type), (9, 13, Type)]
        );
    }

    #[test]
    fn css_hex_colours_and_unit_numbers() {
        assert_eq!(
            one(Language::Css, "color: #fff; margin: 10px 1.5rem 100%;"),
            vec![
                (7, 11, Constant),
                (21, 25, Number),
                (26, 32, Number),
                (33, 37, Number)
            ]
        );
        assert_eq!(one(Language::Css, "#nope {}"), vec![(6, 8, Punctuation)]);
        assert_eq!(
            one(Language::Css, "@media { }"),
            vec![(1, 6, Keyword), (7, 8, Punctuation), (9, 10, Punctuation)]
        );
        assert_eq!(
            one(Language::Css, "content: \"a\"; font: 'b';"),
            vec![(9, 12, Scope::String), (20, 23, Scope::String)]
        );
    }

    #[test]
    fn yaml_comments_need_whitespace_before_the_hash() {
        assert_eq!(
            all(
                Language::Yaml,
                &["key: value # comment", "url: http://x#frag"]
            ),
            vec![vec![(11, 20, Comment)], vec![]]
        );
    }

    #[test]
    fn yaml_quotes_only_open_a_scalar() {
        assert_eq!(
            one(Language::Yaml, "name: \"quoted value\""),
            vec![(6, 20, Scope::String)]
        );
        assert_eq!(one(Language::Yaml, "a-b\"c\""), vec![]);
        assert_eq!(one(Language::Yaml, "- \"x\""), vec![(2, 5, Scope::String)]);
        assert_eq!(
            one(Language::Yaml, "on: off"),
            vec![(0, 2, Constant), (4, 7, Constant)]
        );
    }

    #[test]
    fn html_tags_attributes_and_comments() {
        assert_eq!(
            all(
                Language::Html,
                &[
                    "<div class=\"a\">",
                    "  <br/>",
                    "</div>",
                    "<!-- hidden",
                    "still hidden -->"
                ]
            ),
            vec![
                vec![(1, 4, Keyword), (5, 10, Type), (11, 14, Scope::String)],
                vec![(3, 5, Keyword)],
                vec![(2, 5, Keyword)],
                vec![(0, 11, Comment)],
                vec![(0, 16, Comment)]
            ]
        );
        assert_eq!(
            all(Language::Html, &["<a", "  href=\"x\">text"]),
            vec![
                vec![(1, 2, Keyword)],
                vec![(2, 6, Type), (7, 10, Scope::String)]
            ]
        );
    }

    #[test]
    fn sql_words_match_in_any_case() {
        assert_eq!(
            one(Language::Sql, "SELECT * FROM users WHERE id = 1 -- note"),
            vec![
                (0, 6, Keyword),
                (9, 13, Keyword),
                (20, 25, Keyword),
                (31, 32, Number),
                (33, 40, Comment)
            ]
        );
        assert_eq!(
            one(Language::Sql, "create table t (id integer)"),
            vec![
                (0, 6, Keyword),
                (7, 12, Keyword),
                (15, 16, Punctuation),
                (19, 26, Type),
                (26, 27, Punctuation)
            ]
        );
    }

    #[test]
    fn offsets_are_bytes_on_char_boundaries() {
        let line = "let s = \"héllo 世界\"; // 注释";
        assert_eq!(
            one(Language::Rust, line),
            vec![(0, 3, Keyword), (8, 23, Scope::String), (25, 34, Comment)]
        );
        let spans: Vec<Span> = Language::Rust.highlight(&[line]).remove(0);
        for span in spans {
            assert!(line.is_char_boundary(span.start), "{span:?}");
            assert!(line.is_char_boundary(span.end), "{span:?}");
        }
        assert_eq!(&line[8..23], "\"héllo 世界\"");
        assert_eq!(&line[25..34], "// 注释");
    }

    #[test]
    fn identifiers_may_be_unicode() {
        assert_eq!(
            one(Language::Rust, "let 名称 = 1;"),
            vec![(0, 3, Keyword), (13, 14, Number)]
        );
        assert_eq!(
            one(Language::Python, "def café(): pass"),
            vec![
                (0, 3, Keyword),
                (4, 9, Function),
                (9, 11, Punctuation),
                (13, 17, Keyword)
            ]
        );
    }

    #[test]
    fn a_call_is_a_function_unless_it_is_a_keyword() {
        assert_eq!(
            one(Language::Rust, "load(x); if (x) {}"),
            vec![
                (0, 4, Function),
                (4, 5, Punctuation),
                (6, 7, Punctuation),
                (9, 11, Keyword),
                (12, 13, Punctuation),
                (14, 15, Punctuation),
                (16, 18, Punctuation)
            ]
        );
    }

    #[test]
    fn capitals_mark_types_where_the_language_uses_them() {
        assert_eq!(
            one(Language::Rust, "struct Config { name: String }"),
            vec![
                (0, 6, Keyword),
                (7, 13, Type),
                (14, 15, Punctuation),
                (22, 28, Type),
                (29, 30, Punctuation)
            ]
        );
        assert_eq!(
            one(Language::Rust, "let x = Some(1);"),
            vec![
                (0, 3, Keyword),
                (8, 12, Function),
                (12, 13, Punctuation),
                (13, 14, Number),
                (14, 15, Punctuation)
            ]
        );
        assert_eq!(
            one(Language::Swift, "var view: View = Frame(x)"),
            vec![
                (0, 3, Keyword),
                (10, 14, Type),
                (17, 22, Function),
                (22, 23, Punctuation),
                (24, 25, Punctuation)
            ]
        );
        assert_eq!(
            one(Language::Go, "var c Client"),
            vec![(0, 3, Keyword), (6, 12, Type)]
        );
    }

    #[test]
    fn c_and_java_do_not_guess_types_from_capitals() {
        assert_eq!(one(Language::C, "Foo bar; int x;"), vec![(9, 12, Type)]);
        assert_eq!(
            one(Language::Java, "String getName() { return null; }"),
            vec![
                (0, 6, Type),
                (7, 14, Function),
                (14, 16, Punctuation),
                (17, 18, Punctuation),
                (19, 25, Keyword),
                (26, 30, Constant),
                (32, 33, Punctuation)
            ]
        );
    }

    #[test]
    fn brackets_merge_into_one_run_when_they_touch() {
        assert_eq!(
            one(Language::Rust, "arr[i] = f(x);"),
            vec![
                (3, 4, Punctuation),
                (5, 6, Punctuation),
                (9, 10, Function),
                (10, 11, Punctuation),
                (12, 13, Punctuation)
            ]
        );
        assert_eq!(one(Language::Rust, "([)]"), vec![(0, 4, Punctuation)]);
    }

    #[test]
    fn literals_read_as_constants() {
        assert_eq!(one(Language::Go, "x := true"), vec![(5, 9, Constant)]);
        assert_eq!(
            one(Language::Go, "return nil"),
            vec![(0, 6, Keyword), (7, 10, Constant)]
        );
        assert_eq!(
            one(Language::Python, "return None"),
            vec![(0, 6, Keyword), (7, 11, Constant)]
        );
        assert_eq!(
            one(Language::JavaScript, "return undefined;"),
            vec![(0, 6, Keyword), (7, 16, Constant)]
        );
        assert_eq!(
            one(Language::Json, "{\"a\": true, \"b\": null}"),
            vec![
                (0, 1, Punctuation),
                (1, 4, Scope::String),
                (6, 10, Constant),
                (12, 15, Scope::String),
                (17, 21, Constant),
                (21, 22, Punctuation)
            ]
        );
    }

    #[test]
    fn keywords_belong_to_one_language_only() {
        assert_eq!(one(Language::Rust, "val x = 1;"), vec![(8, 9, Number)]);
        assert_eq!(
            one(Language::Kotlin, "val x = 1"),
            vec![(0, 3, Keyword), (8, 9, Number)]
        );
    }

    #[test]
    fn shell_quotes_do_not_take_escapes() {
        assert_eq!(
            all(
                Language::Shell,
                &["echo \"$HOME\" # note", "printf '%s\\n' $'a\\tb'"]
            ),
            vec![
                vec![(5, 12, Scope::String), (13, 19, Comment)],
                vec![(7, 13, Scope::String), (15, 21, Scope::String)]
            ]
        );
    }

    #[test]
    fn ruby_and_toml_literals() {
        assert_eq!(
            one(Language::Ruby, "def foo(x) # note"),
            vec![
                (0, 3, Keyword),
                (4, 7, Function),
                (7, 8, Punctuation),
                (9, 10, Punctuation),
                (11, 17, Comment)
            ]
        );
        assert_eq!(one(Language::Ruby, "x = nil"), vec![(4, 7, Constant)]);
        assert_eq!(
            all(
                Language::Toml,
                &["key = \"value\" # comment", "enabled = true"]
            ),
            vec![
                vec![(6, 13, Scope::String), (14, 23, Comment)],
                vec![(10, 14, Constant)]
            ]
        );
    }

    #[test]
    fn markdown_colours_fenced_blocks_only() {
        assert_eq!(
            all(
                Language::Markdown,
                &["# Title", "```rust", "fn main() {}", "```", "after"]
            ),
            vec![
                vec![],
                vec![(0, 7, Scope::String)],
                vec![(0, 12, Scope::String)],
                vec![(0, 3, Scope::String)],
                vec![]
            ]
        );
        assert_eq!(
            all(Language::Markdown, &["~~~", "x = 1", "~~~"]),
            vec![
                vec![(0, 3, Scope::String)],
                vec![(0, 5, Scope::String)],
                vec![(0, 3, Scope::String)]
            ]
        );
        assert_eq!(
            all(Language::Markdown, &["```", "still open"]),
            vec![vec![(0, 3, Scope::String)], vec![(0, 10, Scope::String)]]
        );
    }

    #[test]
    fn spans_stay_ordered_and_inside_the_line() {
        let samples = [
            (
                Language::Rust,
                "pub fn run(&self, n: u32) -> Option<String> { /* c */ self.x }",
            ),
            (
                Language::Python,
                "def run(n: int = 1) -> str: return \"héllo\"  # note",
            ),
            (
                Language::TypeScript,
                "export const run = async (n: number) => `${n}`; // note",
            ),
            (Language::Go, "func run(n int) error { return nil }"),
            (Language::Cpp, "std::vector<int> v{1, 2}; // note"),
            (Language::Html, "<a href=\"x\" class='y'>héllo</a>"),
            (Language::Css, "a { color: #fff; margin: 0 10px; }"),
            (Language::Sql, "select /* all */ count(1) from t; -- note"),
            (Language::Yaml, "key: [1, \"two\", true] # note"),
        ];
        for (lang, line) in samples {
            let spans = lang.highlight(&[line]).remove(0);
            let mut end = 0;
            for span in spans {
                assert!(span.start < span.end, "{line:?}: {span:?}");
                assert!(span.start >= end, "{line:?}: {span:?}");
                assert!(span.end <= line.len(), "{line:?}: {span:?}");
                assert!(line.is_char_boundary(span.start), "{line:?}: {span:?}");
                assert!(line.is_char_boundary(span.end), "{line:?}: {span:?}");
                end = span.end;
            }
        }
    }

    #[test]
    fn unfinished_constructs_never_panic() {
        let lines = [
            "/*", "*/", "\"", "'", "\\", "`", "```", "r#\"", "r\"", "<!--", "-->", "<a", "${",
            "\"\"\"", "'''", "#fff", "0x", "1e", "1.", "é", "a''b", "/* /* */",
        ];
        for lang in EVERY {
            for line in lines {
                for spans in lang.highlight(&[line, "", line]) {
                    let mut end = 0;
                    for span in spans {
                        assert!(span.start >= end, "{lang:?} {line:?} {span:?}");
                        assert!(span.end <= line.len(), "{lang:?} {line:?} {span:?}");
                        assert!(line.is_char_boundary(span.start), "{lang:?} {line:?}");
                        assert!(line.is_char_boundary(span.end), "{lang:?} {line:?}");
                        end = span.end;
                    }
                }
            }
        }
    }

    #[test]
    fn every_language_colours_something() {
        let samples = [
            (Language::Rust, "fn main() {}"),
            (Language::TypeScript, "const n: number = 1;"),
            (Language::JavaScript, "function f() {}"),
            (Language::Python, "def f(): pass"),
            (Language::Go, "func f() {}"),
            (Language::Java, "class Foo {}"),
            (Language::Kotlin, "fun main() {}"),
            (Language::Swift, "let x = 1"),
            (Language::C, "int main(void) {}"),
            (Language::Cpp, "int main() {}"),
            (Language::Ruby, "def f; end"),
            (Language::Shell, "if [ -f x ]; then fi"),
            (Language::Toml, "n = 1 # c"),
            (Language::Yaml, "key: value # c"),
            (Language::Json, "{\"a\": 1}"),
            (Language::Html, "<a href=\"x\">t</a>"),
            (Language::Css, "a { color: #fff; }"),
            (Language::Sql, "select 1;"),
            (Language::Markdown, "```"),
        ];
        for (lang, line) in samples {
            assert!(
                !lang.highlight(&[line])[0].is_empty(),
                "{lang:?} left {line:?} plain"
            );
        }
    }
}
