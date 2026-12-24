#![forbid(unsafe_code)]

use crate::ast::CastKind;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LexError {
    #[error("Parse error: syntax error, {message} on line {line}")]
    SyntaxError { message: String, line: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringSegment {
    Literal(String),
    Variable(String),
    ExprSource(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    InlineHtml(String),
    OpenTag,
    OpenTagWithEcho,
    CloseTag,

    Variable(String),
    Ident(String),
    IntLiteral(i64),
    FloatLiteral(String),
    StringLiteral(String),
    InterpolatedString(Vec<StringSegment>),

    // Keywords
    Declare,
    Namespace,
    Use,
    Class,
    Interface,
    Trait,
    Extends,
    Implements,
    Public,
    Protected,
    Private,
    Static,
    Readonly,
    Final,
    Abstract,
    Function,
    Fn,
    Const,
    Return,
    If,
    Elseif,
    Else,
    Endif,
    While,
    Endwhile,
    Do,
    For,
    Endfor,
    Foreach,
    Endforeach,
    As,
    Switch,
    Case,
    Default,
    Endswitch,
    Match,
    Enum,
    Goto,
    Eval,
    Yield,
    Try,
    Catch,
    Finally,
    Throw,
    Break,
    Continue,
    Echo,
    Print,
    Require,
    RequireOnce,
    Include,
    IncludeOnce,
    New,
    Clone,
    Instanceof,
    Isset,
    Unset,
    Empty,
    List,
    Array,
    Global,
    Exit,
    True,
    False,
    Null,
    LogicalAnd,
    LogicalOr,
    LogicalXor,

    // Magic constants
    MagicDir,
    MagicFile,
    MagicLine,
    MagicClass,
    MagicMethod,
    MagicFunction,
    MagicNamespace,

    // Casts
    Cast(CastKind),

    // Operators & Punctuation
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Pow,
    Dot,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    PowAssign,
    DotAssign,
    BitwiseAndAssign,
    BitwiseOrAssign,
    BitwiseXorAssign,
    ShiftLeftAssign,
    ShiftRightAssign,
    NullCoalesceAssign,
    Eq,
    Identical,
    NotEq,
    NotIdentical,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Spaceship,
    BooleanAnd,
    BooleanOr,
    Bang,
    Ampersand,
    Pipe,
    Caret,
    Tilde,
    ShiftLeft,
    ShiftRight,
    NullCoalesce,
    Question,
    Colon,
    DoubleColon,
    Arrow,
    NullsafeArrow,
    DoubleArrow,
    Ellipsis,
    At,
    Inc,
    Dec,
    Dollar,
    Backslash,

    /// Opening `#[` of a PHP 8 attribute list. Contents are ordinary tokens
    /// until the matching `]`.
    HashBracket,

    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Semicolon,
    Comma,

    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Source spelling when a keyword is used as an identifier.
    pub spelling: Option<String>,
    pub kind: TokenKind,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexerMode {
    Html,
    Php,
}

pub struct Lexer<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    mode: LexerMode,
}

impl<'a> Lexer<'a> {
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            line: 1,
            mode: LexerMode::Html,
        }
    }

    pub fn new_php_mode(input: &'a str, start_line: u32) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            line: start_line,
            mode: LexerMode::Php,
        }
    }

    pub fn tokenize(&mut self) -> Result<Vec<Token>, LexError> {
        if self.bytes.len() > crate::MAX_SOURCE_BYTES {
            return Err(LexError::SyntaxError {
                message: "source byte budget exceeded".into(),
                line: self.line,
            });
        }
        let mut tokens = Vec::new();
        while self.pos < self.bytes.len() {
            if tokens.len() >= crate::MAX_TOKENS {
                return Err(LexError::SyntaxError {
                    message: "token budget exceeded".into(),
                    line: self.line,
                });
            }

            match self.mode {
                LexerMode::Html => {
                    self.lex_html(&mut tokens);
                }
                LexerMode::Php => {
                    self.skip_whitespace_and_comments()?;
                    if self.pos >= self.bytes.len() {
                        break;
                    }
                    if let Some(tok) = self.lex_php_token()? {
                        tokens.push(tok);
                    }
                }
            }
        }
        tokens.push(Token {
            spelling: None,
            kind: TokenKind::Eof,
            line: self.line,
        });
        Ok(tokens)
    }

    /// Lossless lexical stream for token_get_all. Trivia is retained separately
    /// from parser tokens; source spelling never comes from Debug formatting.
    pub fn tokenize_lossless(&mut self) -> Result<Vec<(Option<TokenKind>, String, u32)>, LexError> {
        if self.bytes.len() > crate::MAX_SOURCE_BYTES {
            return Err(LexError::SyntaxError {
                message: "source byte budget exceeded".into(),
                line: self.line,
            });
        }
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            if out.len() >= crate::MAX_TOKENS {
                return Err(LexError::SyntaxError {
                    message: "token budget exceeded".into(),
                    line: self.line,
                });
            }
            let start = self.pos;
            let line = self.line;
            if self.mode == LexerMode::Html {
                let mut tokens = Vec::new();
                self.lex_html(&mut tokens);
                let mut offset = start;
                for token in tokens {
                    let end = if let TokenKind::InlineHtml(ref text) = token.kind {
                        offset + text.len()
                    } else {
                        // PHP's open tag includes one following whitespace character.
                        if matches!(token.kind, TokenKind::OpenTag)
                            && self.pos < self.bytes.len()
                            && matches!(self.bytes[self.pos], b' ' | b'\t')
                        {
                            self.pos += 1;
                        }
                        self.pos
                    };
                    out.push((
                        Some(token.kind),
                        self.input[offset..end].to_string(),
                        token.line,
                    ));
                    offset = end;
                }
                continue;
            }
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                    if self.bytes[self.pos] == b'\n' {
                        self.line += 1;
                    }
                    self.pos += 1;
                }
                out.push((None, self.input[start..self.pos].to_string(), line));
                continue;
            }
            if self.starts_with(b"//") || (b == b'#' && !self.starts_with(b"#[")) {
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'\n'
                    && self.bytes[self.pos] != b'\r'
                    && !self.starts_with(b"?>")
                {
                    self.pos += 1;
                }
                out.push((None, self.input[start..self.pos].to_string(), line));
                continue;
            }
            if self.starts_with(b"/*") {
                self.pos += 2;
                while self.pos < self.bytes.len() && !self.starts_with(b"*/") {
                    if self.bytes[self.pos] == b'\n' {
                        self.line += 1;
                    }
                    self.pos += 1;
                }
                if self.pos < self.bytes.len() {
                    self.pos += 2;
                }
                out.push((None, self.input[start..self.pos].to_string(), line));
                continue;
            }
            if let Some(mut token) = self.lex_php_token()? {
                if matches!(token.kind, TokenKind::Backslash)
                    && self.pos < self.bytes.len()
                    && is_ident_start(self.bytes[self.pos])
                {
                    self.read_ident();
                    token.kind = TokenKind::Ident(self.input[start..self.pos].to_string());
                }
                if matches!(token.kind, TokenKind::Ident(_) | TokenKind::Namespace) {
                    while self.pos + 1 < self.bytes.len()
                        && self.bytes[self.pos] == b'\\'
                        && is_ident_start(self.bytes[self.pos + 1])
                    {
                        self.pos += 1;
                        self.read_ident();
                        token.kind = TokenKind::Ident(self.input[start..self.pos].to_string());
                    }
                }
                out.push((
                    Some(token.kind),
                    self.input[start..self.pos].to_string(),
                    line,
                ));
            }
        }
        Ok(out)
    }

    fn lex_html(&mut self, tokens: &mut Vec<Token>) {
        let start = self.pos;
        let start_line = self.line;
        while self.pos < self.bytes.len() {
            if self.starts_with(b"<?") {
                break;
            }
            if self.bytes[self.pos] == b'\n' {
                self.line += 1;
            }
            self.pos += 1;
        }
        if self.pos > start {
            let html = self.input[start..self.pos].to_string();
            tokens.push(Token {
                spelling: None,
                kind: TokenKind::InlineHtml(html),
                line: start_line,
            });
        }
        if self.pos < self.bytes.len() && self.starts_with(b"<?") {
            let tag_line = self.line;
            if self.starts_with_ignore_ascii_case(b"<?php")
                && (self.pos + 5 >= self.bytes.len()
                    || matches!(
                        self.bytes[self.pos + 5],
                        b' ' | b'\t' | b'\r' | b'\n' | b'/'
                    ))
            {
                self.pos += 5;
                // PHP consumes a single immediately following newline after `<?php`
                if self.pos < self.bytes.len() {
                    if self.bytes[self.pos] == b'\r' {
                        self.pos += 1;
                        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                            self.pos += 1;
                        }
                        self.line += 1;
                    } else if self.bytes[self.pos] == b'\n' {
                        self.pos += 1;
                        self.line += 1;
                    }
                }
                self.mode = LexerMode::Php;
                tokens.push(Token {
                    spelling: None,
                    kind: TokenKind::OpenTag,
                    line: tag_line,
                });
            } else if self.starts_with(b"<?=") {
                self.pos += 3;
                self.mode = LexerMode::Php;
                tokens.push(Token {
                    spelling: None,
                    kind: TokenKind::OpenTagWithEcho,
                    line: tag_line,
                });
            } else {
                // Short open tag `<?`
                self.pos += 2;
                self.mode = LexerMode::Php;
                tokens.push(Token {
                    spelling: None,
                    kind: TokenKind::OpenTag,
                    line: tag_line,
                });
            }
        }
    }

    fn skip_whitespace_and_comments(&mut self) -> Result<(), LexError> {
        loop {
            while self.pos < self.bytes.len() {
                match self.bytes[self.pos] {
                    b' ' | b'\t' | b'\r' => self.pos += 1,
                    b'\n' => {
                        self.line += 1;
                        self.pos += 1;
                    }
                    _ => break,
                }
            }
            if self.pos >= self.bytes.len() {
                break;
            }
            // Line comment `//`
            if self.starts_with(b"//") {
                self.pos += 2;
                while self.pos < self.bytes.len() {
                    if self.starts_with(b"?>") {
                        break;
                    }
                    if self.bytes[self.pos] == b'\n' {
                        self.line += 1;
                        self.pos += 1;
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }
            // `#` comment, but leave `#[` for `lex_php_token` (attributes).
            if self.bytes[self.pos] == b'#' {
                if self.starts_with(b"#[") {
                    break;
                } else {
                    self.pos += 1;
                    while self.pos < self.bytes.len() {
                        if self.starts_with(b"?>") {
                            break;
                        }
                        if self.bytes[self.pos] == b'\n' {
                            self.line += 1;
                            self.pos += 1;
                            break;
                        }
                        self.pos += 1;
                    }
                    continue;
                }
            }
            // Block comment `/* ... */`
            if self.starts_with(b"/*") {
                let start_line = self.line;
                self.pos += 2;
                let mut closed = false;
                while self.pos < self.bytes.len() {
                    if self.starts_with(b"*/") {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    if self.bytes[self.pos] == b'\n' {
                        self.line += 1;
                    }
                    self.pos += 1;
                }
                if !closed {
                    return Err(LexError::SyntaxError {
                        message: "unterminated comment".to_string(),
                        line: start_line,
                    });
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn lex_php_token(&mut self) -> Result<Option<Token>, LexError> {
        let line = self.line;
        // Close tag `?>`
        if self.starts_with(b"?>") {
            self.pos += 2;
            // PHP consumes a single trailing newline right after `?>`
            if self.pos < self.bytes.len() {
                if self.bytes[self.pos] == b'\r' {
                    self.pos += 1;
                    if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                        self.pos += 1;
                    }
                    self.line += 1;
                } else if self.bytes[self.pos] == b'\n' {
                    self.pos += 1;
                    self.line += 1;
                }
            }
            self.mode = LexerMode::Html;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::CloseTag,
                line,
            }));
        }

        // Heredoc / Nowdoc `<<<`
        if self.starts_with(b"<<<") {
            return self.lex_heredoc(line).map(Some);
        }

        let b = self.bytes[self.pos];

        // Single-quoted string
        if b == b'\'' {
            return self.lex_single_quoted_string(line).map(Some);
        }

        // Double-quoted string
        if b == b'"' {
            return self.lex_double_quoted_string(line).map(Some);
        }

        // Variable `$ident` or `$`
        if b == b'$' {
            if self.pos + 1 < self.bytes.len() && is_ident_start(self.bytes[self.pos + 1]) {
                self.pos += 1;
                let name = self.read_ident();
                return Ok(Some(Token {
                    spelling: None,
                    kind: TokenKind::Variable(name),
                    line,
                }));
            } else {
                self.pos += 1;
                return Ok(Some(Token {
                    spelling: None,
                    kind: TokenKind::Dollar,
                    line,
                }));
            }
        }

        // Number literal
        if b.is_ascii_digit()
            || (b == b'.'
                && self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos + 1].is_ascii_digit())
        {
            return self.lex_number(line).map(Some);
        }

        // Cast or `(`
        if b == b'(' {
            if let Some(cast_kind) = self.try_lex_cast() {
                return Ok(Some(Token {
                    spelling: None,
                    kind: TokenKind::Cast(cast_kind),
                    line,
                }));
            }
            self.pos += 1;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::LParen,
                line,
            }));
        }

        // Identifier or Keyword
        if is_ident_start(b) {
            let ident = self.read_ident();
            let kind = match_keyword_or_ident(&ident);
            let spelling = if matches!(kind, TokenKind::Ident(_)) {
                None
            } else {
                Some(ident)
            };
            return Ok(Some(Token {
                spelling,
                kind,
                line,
            }));
        }

        // Multi-char operators (3 chars)
        if self.starts_with(b"===") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::Identical,
                line,
            }));
        }
        if self.starts_with(b"!==") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::NotIdentical,
                line,
            }));
        }
        if self.starts_with(b"<=>") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::Spaceship,
                line,
            }));
        }
        if self.starts_with(b"??=") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::NullCoalesceAssign,
                line,
            }));
        }
        if self.starts_with(b"?->") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::NullsafeArrow,
                line,
            }));
        }
        if self.starts_with(b"...") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::Ellipsis,
                line,
            }));
        }
        if self.starts_with(b"**=") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::PowAssign,
                line,
            }));
        }
        if self.starts_with(b"<<=") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::ShiftLeftAssign,
                line,
            }));
        }
        if self.starts_with(b">>=") {
            self.pos += 3;
            return Ok(Some(Token {
                spelling: None,
                kind: TokenKind::ShiftRightAssign,
                line,
            }));
        }

        // 2-char operators
        let two_char = if self.pos + 1 < self.bytes.len() {
            Some([self.bytes[self.pos], self.bytes[self.pos + 1]])
        } else {
            None
        };
        if let Some(pair) = two_char {
            let kind = match &pair {
                b"==" => Some(TokenKind::Eq),
                b"!=" | b"<>" => Some(TokenKind::NotEq),
                b"<=" => Some(TokenKind::LtEq),
                b">=" => Some(TokenKind::GtEq),
                b"&&" => Some(TokenKind::BooleanAnd),
                b"||" => Some(TokenKind::BooleanOr),
                b"??" => Some(TokenKind::NullCoalesce),
                b"->" => Some(TokenKind::Arrow),
                b"::" => Some(TokenKind::DoubleColon),
                b"=>" => Some(TokenKind::DoubleArrow),
                b"++" => Some(TokenKind::Inc),
                b"--" => Some(TokenKind::Dec),
                b"**" => Some(TokenKind::Pow),
                b"+=" => Some(TokenKind::PlusAssign),
                b"-=" => Some(TokenKind::MinusAssign),
                b"*=" => Some(TokenKind::StarAssign),
                b"/=" => Some(TokenKind::SlashAssign),
                b"%=" => Some(TokenKind::PercentAssign),
                b".=" => Some(TokenKind::DotAssign),
                b"&=" => Some(TokenKind::BitwiseAndAssign),
                b"|=" => Some(TokenKind::BitwiseOrAssign),
                b"^=" => Some(TokenKind::BitwiseXorAssign),
                b"<<" => Some(TokenKind::ShiftLeft),
                b">>" => Some(TokenKind::ShiftRight),
                b"#[" => Some(TokenKind::HashBracket),
                _ => None,
            };
            if let Some(k) = kind {
                self.pos += 2;
                return Ok(Some(Token {
                    spelling: None,
                    kind: k,
                    line,
                }));
            }
        }

        // 1-char tokens
        self.pos += 1;
        let kind = match b {
            b'+' => TokenKind::Plus,
            b'-' => TokenKind::Minus,
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b'.' => TokenKind::Dot,
            b'=' => TokenKind::Assign,
            b'<' => TokenKind::Lt,
            b'>' => TokenKind::Gt,
            b'!' => TokenKind::Bang,
            b'&' => TokenKind::Ampersand,
            b'|' => TokenKind::Pipe,
            b'^' => TokenKind::Caret,
            b'~' => TokenKind::Tilde,
            b'?' => TokenKind::Question,
            b':' => TokenKind::Colon,
            b'@' => TokenKind::At,
            b'\\' => TokenKind::Backslash,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b';' => TokenKind::Semicolon,
            b',' => TokenKind::Comma,
            other => {
                return Err(LexError::SyntaxError {
                    message: format!("unexpected character '{}'", other as char),
                    line,
                });
            }
        };
        Ok(Some(Token {
            spelling: None,
            kind,
            line,
        }))
    }

    fn try_lex_cast(&mut self) -> Option<CastKind> {
        let mut idx = self.pos + 1;
        while idx < self.bytes.len() && matches!(self.bytes[idx], b' ' | b'\t') {
            idx += 1;
        }
        let word_start = idx;
        while idx < self.bytes.len() && self.bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        if idx == word_start {
            return None;
        }
        let word = self.input[word_start..idx].to_ascii_lowercase();
        while idx < self.bytes.len() && matches!(self.bytes[idx], b' ' | b'\t') {
            idx += 1;
        }
        if idx >= self.bytes.len() || self.bytes[idx] != b')' {
            return None;
        }
        let kind = match word.as_str() {
            "int" | "integer" => CastKind::Int,
            "float" | "double" | "real" => CastKind::Float,
            "string" | "binary" => CastKind::String,
            "bool" | "boolean" => CastKind::Bool,
            "array" => CastKind::Array,
            "object" => CastKind::Object,
            "unset" => CastKind::Unset,
            _ => return None,
        };
        self.pos = idx + 1;
        Some(kind)
    }

    fn lex_single_quoted_string(&mut self, start_line: u32) -> Result<Token, LexError> {
        self.pos += 1; // skip opening `'`
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let ch = self.current_char();
            if ch == '\'' {
                self.pos += 1;
                return Ok(Token {
                    spelling: None,
                    kind: TokenKind::StringLiteral(out),
                    line: start_line,
                });
            }
            if ch == '\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    break;
                }
                let next = self.current_char();
                self.pos += next.len_utf8();
                if next == '\'' || next == '\\' {
                    out.push(next);
                } else {
                    out.push('\\');
                    out.push(next);
                }
                continue;
            }
            if ch == '\n' {
                self.line += 1;
            }
            self.pos += ch.len_utf8();
            out.push(ch);
        }
        Err(LexError::SyntaxError {
            message: "unterminated single-quoted string".to_string(),
            line: start_line,
        })
    }

    fn lex_double_quoted_string(&mut self, start_line: u32) -> Result<Token, LexError> {
        self.pos += 1; // skip `"`
        let mut segments: Vec<StringSegment> = Vec::new();
        let mut current_lit = String::new();

        while self.pos < self.bytes.len() {
            let ch = self.current_char();
            if ch == '"' {
                self.pos += 1;
                if segments.is_empty() {
                    return Ok(Token {
                        spelling: None,
                        kind: TokenKind::StringLiteral(current_lit),
                        line: start_line,
                    });
                }
                if !current_lit.is_empty() {
                    segments.push(StringSegment::Literal(current_lit));
                }
                return Ok(Token {
                    spelling: None,
                    kind: TokenKind::InterpolatedString(segments),
                    line: start_line,
                });
            }
            if ch == '\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    break;
                }
                let esc = self.read_escape_sequence();
                push_escaped(&mut current_lit, &esc);
                continue;
            }
            // Complex interpolation `{$expr}` or `${expr}`
            if (ch == '{' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'$')
                || (ch == '$'
                    && self.pos + 1 < self.bytes.len()
                    && self.bytes[self.pos + 1] == b'{')
            {
                if !current_lit.is_empty() {
                    segments.push(StringSegment::Literal(std::mem::take(&mut current_lit)));
                }
                self.pos += 2; // skip `{$` or `${`
                let expr_start = self.pos;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    match self.bytes[self.pos] {
                        b'{' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            self.pos += 1;
                        }
                        b'\n' => {
                            self.line += 1;
                            self.pos += 1;
                        }
                        _ => self.pos += 1,
                    }
                }
                let inner = &self.input[expr_start..self.pos];
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'}' {
                    self.pos += 1;
                }
                let expr_src = format!("${inner}");
                segments.push(StringSegment::ExprSource(expr_src));
                continue;
            }
            // Simple interpolation `$var`, `$var->prop`, or `$var[idx]`
            if ch == '$'
                && self.pos + 1 < self.bytes.len()
                && is_ident_start(self.bytes[self.pos + 1])
            {
                if !current_lit.is_empty() {
                    segments.push(StringSegment::Literal(std::mem::take(&mut current_lit)));
                }
                self.pos += 1; // skip `$`
                let var_name = self.read_ident();
                if self.starts_with(b"->")
                    && self.pos + 2 < self.bytes.len()
                    && is_ident_start(self.bytes[self.pos + 2])
                {
                    self.pos += 2;
                    let prop = self.read_ident();
                    segments.push(StringSegment::ExprSource(format!("${var_name}->{prop}")));
                } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'[' {
                    self.pos += 1;
                    let idx_start = self.pos;
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b']' {
                        self.pos += 1;
                    }
                    let idx_raw = self.input[idx_start..self.pos].trim();
                    if self.pos < self.bytes.len() && self.bytes[self.pos] == b']' {
                        self.pos += 1;
                    }
                    // In `"$arr[key]"`, bare identifier index is treated as string key `'key'`
                    let formatted_idx = if !idx_raw.starts_with('$')
                        && !idx_raw.starts_with('\'')
                        && !idx_raw.starts_with('"')
                        && idx_raw.parse::<i64>().is_err()
                    {
                        format!("'{idx_raw}'")
                    } else {
                        idx_raw.to_string()
                    };
                    segments.push(StringSegment::ExprSource(format!(
                        "${var_name}[{formatted_idx}]"
                    )));
                } else {
                    segments.push(StringSegment::Variable(var_name));
                }
                continue;
            }
            if ch == '\n' {
                self.line += 1;
            }
            self.pos += ch.len_utf8();
            current_lit.push(ch);
        }

        Err(LexError::SyntaxError {
            message: "unterminated double-quoted string".to_string(),
            line: start_line,
        })
    }

    fn lex_heredoc(&mut self, start_line: u32) -> Result<Token, LexError> {
        self.pos += 3; // skip `<<<`
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t') {
            self.pos += 1;
        }
        let mut is_nowdoc = false;
        let quote = if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'\'' | b'"') {
            let q = self.bytes[self.pos];
            is_nowdoc = q == b'\'';
            self.pos += 1;
            Some(q)
        } else {
            None
        };
        let label = self.read_ident();
        if label.is_empty() {
            return Err(LexError::SyntaxError {
                message: "invalid heredoc/nowdoc identifier".to_string(),
                line: start_line,
            });
        }
        if let Some(q) = quote {
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != q {
                return Err(LexError::SyntaxError {
                    message: "unclosed heredoc/nowdoc quote".to_string(),
                    line: start_line,
                });
            }
            self.pos += 1;
        }
        // Expect newline after heredoc header
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\r' {
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
            self.pos += 1;
            self.line += 1;
        }

        let mut lines: Vec<&str> = Vec::new();
        let mut closing_indent = "";

        while self.pos < self.bytes.len() {
            let line_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                self.pos += 1;
            }
            let raw_line = &self.input[line_start..self.pos];
            let line_str = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let trimmed_start = line_str.trim_start_matches([' ', '\t']);
            let indent_len = line_str.len() - trimmed_start.len();

            if let Some(after_label) = trimmed_start.strip_prefix(&label) {
                let valid_end = after_label.is_empty()
                    || after_label.starts_with(';')
                    || after_label.starts_with(',')
                    || after_label.starts_with(')')
                    || after_label.starts_with(']');
                if valid_end {
                    closing_indent = &line_str[..indent_len];
                    // Rewind `self.pos` to right after `label` so trailing `;`, `)`, `,` are lexed normally
                    self.pos = line_start + indent_len + label.len();
                    let mut body = String::new();
                    for (i, l) in lines.iter().enumerate() {
                        if i > 0 {
                            body.push('\n');
                        }
                        let stripped = l.strip_prefix(closing_indent).unwrap_or(l);
                        body.push_str(stripped);
                    }
                    if is_nowdoc || !body.contains('$') {
                        return Ok(Token {
                            spelling: None,
                            kind: TokenKind::StringLiteral(body),
                            line: start_line,
                        });
                    }
                    // Parse heredoc body using double-quoted interpolation rules
                    let escaped = body.replace('"', "\\\"");
                    let wrapped = format!("\"{escaped}\"");
                    let mut sub = Lexer::new_php_mode(&wrapped, start_line);
                    if let Some(tok) = sub.lex_php_token()? {
                        return Ok(tok);
                    }
                    return Ok(Token {
                        spelling: None,
                        kind: TokenKind::StringLiteral(body),
                        line: start_line,
                    });
                }
            }
            lines.push(line_str);
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                self.pos += 1;
                self.line += 1;
            }
        }

        let _ = closing_indent;
        Err(LexError::SyntaxError {
            message: format!("unterminated heredoc/nowdoc <<<{label}"),
            line: start_line,
        })
    }

    fn read_escape_sequence(&mut self) -> String {
        let ch = self.current_char();
        self.pos += ch.len_utf8();
        match ch {
            'n' => "\n".to_string(),
            'r' => "\r".to_string(),
            't' => "\t".to_string(),
            'v' => "\x0B".to_string(),
            'e' => "\x1B".to_string(),
            'f' => "\x0C".to_string(),
            '\\' => "\\".to_string(),
            '$' => "$".to_string(),
            '"' => "\"".to_string(),
            'x' => {
                let mut hex_str = String::new();
                for _ in 0..2 {
                    if self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_hexdigit() {
                        hex_str.push(self.bytes[self.pos] as char);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if let Ok(byte) = u8::from_str_radix(&hex_str, 16) {
                    raw_byte_char(byte).to_string()
                } else {
                    format!("\\x{hex_str}")
                }
            }
            'u' if self.bytes.get(self.pos) == Some(&b'{') => {
                let end = self.bytes[self.pos..].iter().position(|&b| b == b'}');
                let hex = end.and_then(|e| {
                    std::str::from_utf8(&self.bytes[self.pos + 1..self.pos + e]).ok()
                });
                match (
                    end,
                    hex.and_then(|h| u32::from_str_radix(h, 16).ok())
                        .and_then(char::from_u32),
                ) {
                    (Some(e), Some(c)) => {
                        self.pos += e + 1;
                        c.to_string()
                    }
                    _ => "\\u".to_string(),
                }
            }
            '0'..='7' => {
                let mut v = ch as u32 - '0' as u32;
                for _ in 0..2 {
                    match self.bytes.get(self.pos) {
                        Some(b @ b'0'..=b'7') => {
                            v = v * 8 + u32::from(b - b'0');
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                raw_byte_char((v & 0xFF) as u8).to_string()
            }
            other => {
                if other == '\n' {
                    self.line += 1;
                }
                format!("\\{other}")
            }
        }
    }

    fn lex_number(&mut self, line: u32) -> Result<Token, LexError> {
        let start = self.pos;
        if self.bytes[self.pos] == b'0' && self.pos + 1 < self.bytes.len() {
            match self.bytes[self.pos + 1] {
                b'x' | b'X' => {
                    self.pos += 2;
                    let hex_start = self.pos;
                    while self.pos < self.bytes.len()
                        && (self.bytes[self.pos].is_ascii_hexdigit()
                            || self.bytes[self.pos] == b'_')
                    {
                        self.pos += 1;
                    }
                    let clean: String = self.input[hex_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    return self.radix_number(&clean, 16, line);
                }
                b'b' | b'B' => {
                    self.pos += 2;
                    let bin_start = self.pos;
                    while self.pos < self.bytes.len()
                        && matches!(self.bytes[self.pos], b'0' | b'1' | b'_')
                    {
                        self.pos += 1;
                    }
                    let clean: String = self.input[bin_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    return self.radix_number(&clean, 2, line);
                }
                b'o' | b'O' => {
                    self.pos += 2;
                    let oct_start = self.pos;
                    while self.pos < self.bytes.len()
                        && matches!(self.bytes[self.pos], b'0'..=b'7' | b'_')
                    {
                        self.pos += 1;
                    }
                    let clean: String = self.input[oct_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    return self.radix_number(&clean, 8, line);
                }
                _ => {}
            }
        }

        let mut is_float = false;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            {
                is_float = true;
                self.pos += 1;
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'_')
                {
                    self.pos += 1;
                }
            }
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            is_float = true;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            while self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'_')
            {
                self.pos += 1;
            }
        }

        let clean: String = self.input[start..self.pos]
            .chars()
            .filter(|c| *c != '_')
            .collect();
        if is_float {
            Ok(Token {
                spelling: None,
                kind: TokenKind::FloatLiteral(clean),
                line,
            })
        } else if clean.len() > 1 && clean.starts_with('0') {
            self.radix_number(&clean, 8, line)
        } else if let Ok(i) = clean.parse::<i64>() {
            Ok(Token {
                spelling: None,
                kind: TokenKind::IntLiteral(i),
                line,
            })
        } else {
            Ok(Token {
                spelling: None,
                kind: TokenKind::FloatLiteral(clean),
                line,
            })
        }
    }

    fn radix_number(&self, digits: &str, radix: u32, line: u32) -> Result<Token, LexError> {
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return Err(LexError::SyntaxError {
                message: "Invalid numeric literal".into(),
                line,
            });
        }
        let kind = match i64::from_str_radix(digits, radix) {
            Ok(value) => TokenKind::IntLiteral(value),
            Err(_) => {
                let value = digits.chars().fold(0.0, |value, digit| {
                    value * radix as f64 + digit.to_digit(radix).unwrap() as f64
                });
                TokenKind::FloatLiteral(value.to_string())
            }
        };
        Ok(Token {
            spelling: None,
            kind,
            line,
        })
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
            self.pos += 1;
        }
        self.input[start..self.pos].to_string()
    }

    fn current_char(&self) -> char {
        self.input[self.pos..].chars().next().unwrap_or('\0')
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(prefix)
    }

    fn starts_with_ignore_ascii_case(&self, prefix: &[u8]) -> bool {
        if self.pos + prefix.len() > self.bytes.len() {
            return false;
        }
        self.bytes[self.pos..self.pos + prefix.len()].eq_ignore_ascii_case(prefix)
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn match_keyword_or_ident(ident: &str) -> TokenKind {
    match ident.to_ascii_lowercase().as_str() {
        "declare" => TokenKind::Declare,
        "namespace" => TokenKind::Namespace,
        "use" => TokenKind::Use,
        "class" => TokenKind::Class,
        "interface" => TokenKind::Interface,
        "trait" => TokenKind::Trait,
        "extends" => TokenKind::Extends,
        "implements" => TokenKind::Implements,
        "public" => TokenKind::Public,
        "protected" => TokenKind::Protected,
        "private" => TokenKind::Private,
        "static" => TokenKind::Static,
        "readonly" => TokenKind::Readonly,
        "final" => TokenKind::Final,
        "abstract" => TokenKind::Abstract,
        "function" => TokenKind::Function,
        "fn" => TokenKind::Fn,
        "const" => TokenKind::Const,
        "return" => TokenKind::Return,
        "if" => TokenKind::If,
        "elseif" => TokenKind::Elseif,
        "else" => TokenKind::Else,
        "endif" => TokenKind::Endif,
        "while" => TokenKind::While,
        "endwhile" => TokenKind::Endwhile,
        "do" => TokenKind::Do,
        "for" => TokenKind::For,
        "endfor" => TokenKind::Endfor,
        "foreach" => TokenKind::Foreach,
        "endforeach" => TokenKind::Endforeach,
        "as" => TokenKind::As,
        "switch" => TokenKind::Switch,
        "case" => TokenKind::Case,
        "default" => TokenKind::Default,
        "endswitch" => TokenKind::Endswitch,
        "match" => TokenKind::Match,
        "enum" => TokenKind::Enum,
        "goto" => TokenKind::Goto,
        "eval" => TokenKind::Eval,
        "yield" => TokenKind::Yield,
        "try" => TokenKind::Try,
        "catch" => TokenKind::Catch,
        "finally" => TokenKind::Finally,
        "throw" => TokenKind::Throw,
        "break" => TokenKind::Break,
        "continue" => TokenKind::Continue,
        "echo" => TokenKind::Echo,
        "print" => TokenKind::Print,
        "require" => TokenKind::Require,
        "require_once" => TokenKind::RequireOnce,
        "include" => TokenKind::Include,
        "include_once" => TokenKind::IncludeOnce,
        "new" => TokenKind::New,
        "clone" => TokenKind::Clone,
        "instanceof" => TokenKind::Instanceof,
        "isset" => TokenKind::Isset,
        "unset" => TokenKind::Unset,
        "empty" => TokenKind::Empty,
        "list" => TokenKind::List,
        "array" => TokenKind::Array,
        "global" => TokenKind::Global,
        "exit" | "die" => TokenKind::Exit,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "null" => TokenKind::Null,
        "and" => TokenKind::LogicalAnd,
        "or" => TokenKind::LogicalOr,
        "xor" => TokenKind::LogicalXor,
        "__dir__" => TokenKind::MagicDir,
        "__file__" => TokenKind::MagicFile,
        "__line__" => TokenKind::MagicLine,
        "__class__" => TokenKind::MagicClass,
        "__method__" => TokenKind::MagicMethod,
        "__function__" => TokenKind::MagicFunction,
        "__namespace__" => TokenKind::MagicNamespace,
        _ => TokenKind::Ident(ident.to_string()),
    }
}

/// A byte from a `\x`/octal escape, in PHC's binary-safe string encoding.
fn raw_byte_char(b: u8) -> char {
    phc_value::string_from_bytes(&[b])
        .chars()
        .next()
        .unwrap_or('\u{FFFD}')
}

/// Appends an escape result; raw bytes that complete a UTF-8 sequence are re-joined so that
/// `"\xC3\xA9"` and `"é"` are the same string.
fn push_escaped(lit: &mut String, esc: &str) {
    lit.push_str(esc);
    if esc.as_bytes().contains(&0xF4) {
        *lit = phc_value::string_from_bytes(&phc_value::php_bytes(lit));
    }
}
