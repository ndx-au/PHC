//! PHP tokenizer metadata and lossless source tokens using PHC's lexer.
//! Numeric IDs are pinned to the PHP 8.4 reference lane; callers should use constants.
use crate::{NativeResult, arg_int, arg_str, arr_val, str_val};
use phc_syntax::{Lexer, TokenKind};
use phc_value::{PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate};

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("token_get_all", token_get_all);
    reg.register_function("token_name", token_name);
    for &(name, id) in TOKEN_TABLE {
        reg.register_constant(name, PhpValue::Int(id));
    }
}
const TOKEN_TABLE: &[(&str, i64)] = &[
    ("T_LNUMBER", 260),
    ("T_DNUMBER", 261),
    ("T_STRING", 262),
    ("T_NAME_FULLY_QUALIFIED", 263),
    ("T_NAME_RELATIVE", 264),
    ("T_NAME_QUALIFIED", 265),
    ("T_VARIABLE", 266),
    ("T_INLINE_HTML", 267),
    ("T_ENCAPSED_AND_WHITESPACE", 268),
    ("T_CONSTANT_ENCAPSED_STRING", 269),
    ("T_STRING_VARNAME", 270),
    ("T_NUM_STRING", 271),
    ("T_INCLUDE", 272),
    ("T_INCLUDE_ONCE", 273),
    ("T_EVAL", 274),
    ("T_REQUIRE", 275),
    ("T_REQUIRE_ONCE", 276),
    ("T_LOGICAL_OR", 277),
    ("T_LOGICAL_XOR", 278),
    ("T_LOGICAL_AND", 279),
    ("T_PRINT", 280),
    ("T_YIELD", 281),
    ("T_YIELD_FROM", 282),
    ("T_INSTANCEOF", 283),
    ("T_NEW", 284),
    ("T_CLONE", 285),
    ("T_EXIT", 286),
    ("T_IF", 287),
    ("T_ELSEIF", 288),
    ("T_ELSE", 289),
    ("T_ENDIF", 290),
    ("T_ECHO", 291),
    ("T_DO", 292),
    ("T_WHILE", 293),
    ("T_ENDWHILE", 294),
    ("T_FOR", 295),
    ("T_ENDFOR", 296),
    ("T_FOREACH", 297),
    ("T_ENDFOREACH", 298),
    ("T_DECLARE", 299),
    ("T_ENDDECLARE", 300),
    ("T_AS", 301),
    ("T_SWITCH", 302),
    ("T_ENDSWITCH", 303),
    ("T_CASE", 304),
    ("T_DEFAULT", 305),
    ("T_MATCH", 306),
    ("T_BREAK", 307),
    ("T_CONTINUE", 308),
    ("T_GOTO", 309),
    ("T_FUNCTION", 310),
    ("T_FN", 311),
    ("T_CONST", 312),
    ("T_RETURN", 313),
    ("T_TRY", 314),
    ("T_CATCH", 315),
    ("T_FINALLY", 316),
    ("T_THROW", 317),
    ("T_USE", 318),
    ("T_INSTEADOF", 319),
    ("T_GLOBAL", 320),
    ("T_STATIC", 321),
    ("T_ABSTRACT", 322),
    ("T_FINAL", 323),
    ("T_PRIVATE", 324),
    ("T_PROTECTED", 325),
    ("T_PUBLIC", 326),
    ("T_PRIVATE_SET", 327),
    ("T_PROTECTED_SET", 328),
    ("T_PUBLIC_SET", 329),
    ("T_READONLY", 330),
    ("T_VAR", 331),
    ("T_UNSET", 332),
    ("T_ISSET", 333),
    ("T_EMPTY", 334),
    ("T_HALT_COMPILER", 335),
    ("T_CLASS", 336),
    ("T_TRAIT", 337),
    ("T_INTERFACE", 338),
    ("T_ENUM", 339),
    ("T_EXTENDS", 340),
    ("T_IMPLEMENTS", 341),
    ("T_NAMESPACE", 342),
    ("T_LIST", 343),
    ("T_ARRAY", 344),
    ("T_CALLABLE", 345),
    ("T_LINE", 346),
    ("T_FILE", 347),
    ("T_DIR", 348),
    ("T_CLASS_C", 349),
    ("T_TRAIT_C", 350),
    ("T_METHOD_C", 351),
    ("T_FUNC_C", 352),
    ("T_PROPERTY_C", 353),
    ("T_NS_C", 354),
    ("T_ATTRIBUTE", 355),
    ("T_PLUS_EQUAL", 356),
    ("T_MINUS_EQUAL", 357),
    ("T_MUL_EQUAL", 358),
    ("T_DIV_EQUAL", 359),
    ("T_CONCAT_EQUAL", 360),
    ("T_MOD_EQUAL", 361),
    ("T_AND_EQUAL", 362),
    ("T_OR_EQUAL", 363),
    ("T_XOR_EQUAL", 364),
    ("T_SL_EQUAL", 365),
    ("T_SR_EQUAL", 366),
    ("T_COALESCE_EQUAL", 367),
    ("T_BOOLEAN_OR", 368),
    ("T_BOOLEAN_AND", 369),
    ("T_IS_EQUAL", 370),
    ("T_IS_NOT_EQUAL", 371),
    ("T_IS_IDENTICAL", 372),
    ("T_IS_NOT_IDENTICAL", 373),
    ("T_IS_SMALLER_OR_EQUAL", 374),
    ("T_IS_GREATER_OR_EQUAL", 375),
    ("T_SPACESHIP", 376),
    ("T_SL", 377),
    ("T_SR", 378),
    ("T_INC", 379),
    ("T_DEC", 380),
    ("T_INT_CAST", 381),
    ("T_DOUBLE_CAST", 382),
    ("T_STRING_CAST", 383),
    ("T_ARRAY_CAST", 384),
    ("T_OBJECT_CAST", 385),
    ("T_BOOL_CAST", 386),
    ("T_UNSET_CAST", 387),
    ("T_OBJECT_OPERATOR", 388),
    ("T_NULLSAFE_OBJECT_OPERATOR", 389),
    ("T_DOUBLE_ARROW", 390),
    ("T_COMMENT", 391),
    ("T_DOC_COMMENT", 392),
    ("T_OPEN_TAG", 393),
    ("T_OPEN_TAG_WITH_ECHO", 394),
    ("T_CLOSE_TAG", 395),
    ("T_WHITESPACE", 396),
    ("T_START_HEREDOC", 397),
    ("T_END_HEREDOC", 398),
    ("T_DOLLAR_OPEN_CURLY_BRACES", 399),
    ("T_CURLY_OPEN", 400),
    ("T_PAAMAYIM_NEKUDOTAYIM", 401),
    ("T_NS_SEPARATOR", 402),
    ("T_ELLIPSIS", 403),
    ("T_COALESCE", 404),
    ("T_POW", 405),
    ("T_POW_EQUAL", 406),
    ("T_AMPERSAND_FOLLOWED_BY_VAR_OR_VARARG", 407),
    ("T_AMPERSAND_NOT_FOLLOWED_BY_VAR_OR_VARARG", 408),
    ("T_BAD_CHARACTER", 409),
    ("T_DOUBLE_COLON", 401),
    ("TOKEN_PARSE", 1),
];
fn spelling_id(text: &str) -> Option<i64> {
    Some(match text.to_ascii_lowercase().as_str() {
        "include" => 272,
        "include_once" => 273,
        "eval" => 274,
        "require" => 275,
        "require_once" => 276,
        "or" => 277,
        "xor" => 278,
        "and" => 279,
        "print" => 280,
        "yield" => 281,
        "instanceof" => 283,
        "new" => 284,
        "clone" => 285,
        "exit" => 286,
        "if" => 287,
        "elseif" => 288,
        "else" => 289,
        "endif" => 290,
        "echo" => 291,
        "do" => 292,
        "while" => 293,
        "endwhile" => 294,
        "for" => 295,
        "endfor" => 296,
        "foreach" => 297,
        "endforeach" => 298,
        "declare" => 299,
        "enddeclare" => 300,
        "as" => 301,
        "switch" => 302,
        "endswitch" => 303,
        "case" => 304,
        "default" => 305,
        "match" => 306,
        "break" => 307,
        "continue" => 308,
        "goto" => 309,
        "function" => 310,
        "fn" => 311,
        "const" => 312,
        "return" => 313,
        "try" => 314,
        "catch" => 315,
        "finally" => 316,
        "throw" => 317,
        "use" => 318,
        "insteadof" => 319,
        "global" => 320,
        "static" => 321,
        "abstract" => 322,
        "final" => 323,
        "private" => 324,
        "protected" => 325,
        "public" => 326,
        "readonly" => 330,
        "var" => 331,
        "unset" => 332,
        "isset" => 333,
        "empty" => 334,
        "__halt_compiler" => 335,
        "class" => 336,
        "trait" => 337,
        "interface" => 338,
        "enum" => 262,
        "extends" => 340,
        "implements" => 341,
        "namespace" => 342,
        "list" => 343,
        "array" => 344,
        "callable" => 345,
        "__line__" => 346,
        "__file__" => 347,
        "__dir__" => 348,
        "__class__" => 349,
        "__trait__" => 350,
        "__method__" => 351,
        "__function__" => 352,
        "__namespace__" => 354,
        "=>" => 390,
        "++" => 379,
        "--" => 380,
        "==" => 370,
        "===" => 372,
        "!=" => 371,
        "<>" => 371,
        "!==" => 373,
        "<=" => 374,
        ">=" => 375,
        "<=>" => 376,
        "+=" => 356,
        "-=" => 357,
        "*=" => 358,
        "/=" => 359,
        ".=" => 360,
        "%=" => 361,
        "&=" => 362,
        "|=" => 363,
        "^=" => 364,
        "<<" => 377,
        ">>" => 378,
        "<<=" => 365,
        ">>=" => 366,
        "**" => 405,
        "**=" => 406,
        "&&" => 369,
        "||" => 368,
        "??" => 404,
        "??=" => 367,
        "->" => 388,
        "?->" => 389,
        "::" => 401,
        "..." => 403,
        "\\" => 402,
        "#[" => 355,
        "&" => 408,
        _ => return None,
    })
}
fn token_id(kind: &Option<TokenKind>, text: &str, previous: Option<i64>) -> Option<i64> {
    Some(match kind {
        None if text.starts_with("/**")
            && text
                .as_bytes()
                .get(3)
                .is_some_and(|b| b.is_ascii_whitespace()) =>
        {
            392
        }
        None if text.starts_with("/*") || text.starts_with("//") || text.starts_with('#') => 391,
        None => 396,
        Some(TokenKind::OpenTag) => 393,
        Some(TokenKind::OpenTagWithEcho) => 394,
        Some(TokenKind::CloseTag) => 395,
        Some(TokenKind::InlineHtml(_)) => 267,
        Some(TokenKind::Variable(_)) => 266,
        Some(TokenKind::IntLiteral(_)) => 260,
        Some(TokenKind::FloatLiteral(_)) => 261,
        Some(TokenKind::StringLiteral(_) | TokenKind::InterpolatedString(_)) => 269,
        _ if matches!(previous, Some(388 | 389))
            && text
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b >= 0x80) =>
        {
            262
        }
        Some(TokenKind::Ident(_)) if text.starts_with('\\') => 263,
        Some(TokenKind::Ident(_)) if text.to_ascii_lowercase().starts_with("namespace\\") => 264,
        Some(TokenKind::Ident(_)) if text.contains('\\') => 265,
        Some(TokenKind::Ident(_) | TokenKind::True | TokenKind::False | TokenKind::Null) => {
            spelling_id(text).unwrap_or(262)
        }
        _ => return spelling_id(text),
    })
}
fn token_get_all(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let src = arg_str(iso, ctx, 0)?;
    iso.check_budget(src.len().saturating_mul(8))?;
    let tokens = Lexer::new(&src)
        .tokenize_lossless()
        .map_err(|e| iso.throw_error("ParseError", &e.to_string()))?;
    let mut out = PhpArray::new();
    let mut previous = None;
    for (kind, text, line) in tokens {
        let id = token_id(&kind, &text, previous);
        if !matches!(id, Some(391 | 392 | 396)) {
            previous = id;
        }
        if let Some(id) = id {
            out.push(PhpValue::from_array(PhpArray::from_vec(vec![
                PhpValue::Int(id),
                str_val(text),
                PhpValue::Int(line as i64),
            ])));
        } else {
            out.push(str_val(text));
        }
    }
    Ok(arr_val(out))
}
fn token_name(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = arg_int(ctx, 0, 0);
    Ok(TOKEN_TABLE
        .iter()
        .find(|(n, v)| *v == id && *n != "T_PAAMAYIM_NEKUDOTAYIM" && *n != "TOKEN_PARSE")
        .map(|(n, _)| str_val(*n))
        .unwrap_or_else(|| str_val("UNKNOWN")))
}
