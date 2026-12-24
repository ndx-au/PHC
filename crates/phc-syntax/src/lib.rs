#![forbid(unsafe_code)]

pub mod ast;
pub mod lexer;
pub mod parser;

pub use ast::*;
pub use lexer::{LexError, Lexer, Token, TokenKind};
pub use parser::{ParseError, Parser};
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SyntaxError {
    #[error(transparent)]
    Lex(#[from] LexError),
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// Drupal/Symfony trees include large generated PHP (classmaps, mime maps). Keep
/// a hard cap, but one large enough for those files rather than a 1 MiB toy limit.
pub const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TOKENS: usize = 1_048_576;

pub fn parse_php_source(source: &str, file_path: Option<PathBuf>) -> Result<Program, SyntaxError> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize()?;
    let mut parser = Parser::new(tokens);
    let program = parser.parse_program(file_path)?;
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_budgets_reject_deep_and_long_expressions() {
        let deep = format!("<?php $x={}1{};", "(".repeat(1000), ")".repeat(1000));
        assert!(parse_php_source(&deep, None).is_err());
        let chain = format!(
            "<?php $x={};",
            std::iter::repeat_n("1", 1000).collect::<Vec<_>>().join("+")
        );
        assert!(parse_php_source(&chain, None).is_err());
        assert!(parse_php_source(&" ".repeat(MAX_SOURCE_BYTES + 1), None).is_err());
        assert!(parse_php_source("<?php $x=(1+2)*3;", None).is_ok());
    }

    #[test]
    fn test_parse_inline_html_and_short_echo() {
        let src = r#"<h1>Hello <?= e($user["name"]) ?></h1><?php $x = 1 + 2; ?>"#;
        let prog = parse_php_source(src, None).expect("should parse template");
        assert_eq!(prog.statements.len(), 4);
        assert_eq!(prog.statements[0], Stmt::InlineHtml("<h1>Hello ".into()));
        assert!(matches!(prog.statements[1], Stmt::Echo(_)));
        assert_eq!(prog.statements[2], Stmt::InlineHtml("</h1>".into()));
        assert!(matches!(prog.statements[3], Stmt::Expr { .. }));
    }

    #[test]
    fn test_parse_php8_match_and_closures() {
        let src = r#"<?php
        declare(strict_types=1);
        $fn = static fn($v) => $v !== null && $v !== "";
        $res = match (true) {
            $path === "/" && $method === "GET" => (function () use ($fn): void {
                echo "home";
            })(),
            default => "404",
        };
        "#;
        let prog = parse_php_source(src, None).expect("should parse match & closures");
        assert!(prog.strict_types);
        assert_eq!(prog.statements.len(), 3);
    }

    #[test]
    fn test_parse_class_and_methods() {
        let src = r#"<?php
        namespace Config;
        use PDO;
        use PDOException;

        class Database {
            private static ?PDO $instance = null;
            public function __construct(private array $config) {}
            public static function getInstance(array $config): PDO {
                if (self::$instance === null) {
                    self::$instance = new PDO("sqlite::memory:");
                }
                return self::$instance;
            }
        }
        "#;
        let prog = parse_php_source(src, None).expect("should parse class");
        assert!(
            prog.statements
                .iter()
                .any(|s| matches!(s, Stmt::ClassDecl { name, .. } if name == "Database"))
        );
    }

    #[test]
    fn parse_php81_enum_attributes_generators_and_intersection() {
        let src = r#"<?php
        #[\Attribute]
        class Route {
            public function __construct(public string $path) {}
        }
        #[Route('/item')]
        enum Status: string implements \Stringable {
            case Draft = 'draft';
            case Live = 'live';
            public function __toString(): string { return $this->value; }
        }
        function walk(Iterator&Countable $it): never {
            foreach ($it as $k => $v) {
                yield $k => $v;
            }
            yield from $it;
        }
        $anon = new class ($x) extends Status {
            public function __construct(private int $n) {}
        };
        "#;
        let prog = parse_php_source(src, None).expect("php 8.1 surface should parse");
        let enum_decl = prog
            .statements
            .iter()
            .find_map(|s| match s {
                Stmt::ClassDecl {
                    name,
                    is_enum,
                    enum_backing,
                    enum_cases,
                    attributes,
                    ..
                } if name == "Status" => Some((
                    *is_enum,
                    enum_backing.clone(),
                    enum_cases.len(),
                    attributes.len(),
                )),
                _ => None,
            })
            .expect("Status enum");
        assert!(enum_decl.0);
        assert_eq!(enum_decl.1.as_deref(), Some("string"));
        assert_eq!(enum_decl.2, 2);
        assert_eq!(enum_decl.3, 1);
        assert!(prog.statements.iter().any(|s| matches!(
            s,
            Stmt::FunctionDecl { name, return_type, .. }
                if name == "walk" && return_type.as_deref() == Some("never")
        )));
        assert!(prog.statements.iter().any(|s| matches!(
            s,
            Stmt::Expr { expr: Expr::Assign { value, .. }, .. }
                if matches!(value.as_ref(), Expr::AnonymousClass { .. })
        )));
    }

    #[test]
    fn parse_first_class_callables() {
        let src = r#"<?php
        $a = strlen(...);
        $b = $obj->method(...);
        $c = Foo::bar(...);
        $d = [$obj, 'method'](...);
        "#;
        let prog = parse_php_source(src, None).expect("first-class callables should parse");
        let fcc = prog
            .statements
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    Stmt::Expr { expr: Expr::Assign { value, .. }, .. }
                        if matches!(value.as_ref(), Expr::FirstClassCallable { .. })
                )
            })
            .count();
        assert_eq!(fcc, 4, "{prog:?}");
    }

    #[test]
    fn parse_new_with_variable_class_name() {
        let src = r#"<?php
        $runtime = new $_SERVER['APP_RUNTIME']($opts);
        $obj = new $className();
        $p = new $foo->bar();
        "#;
        parse_php_source(src, None).expect("variable class names should parse");
    }

    #[test]
    fn parse_assignment_under_not_and_silence() {
        let src = r#"<?php
        if (!$runtime = foo()) { echo 'x'; }
        @$a = 1;
        "#;
        parse_php_source(src, None).expect("!$var = expr should parse as !(assign)");
    }

    #[test]
    fn parse_assignment_in_ternary_else() {
        let src = r#"<?php
        $runtime = class_exists($runtime) ? $runtime : $this->options['runtimes'][$type] = false;
        "#;
        parse_php_source(src, None).expect("ternary else assignment should parse");
    }

    #[test]
    fn parse_assignment_on_rhs_of_comparison_inside_and() {
        let src = r#"<?php
        if ($mimeType && false !== $pos = strpos($mimeType, ';')) { echo $pos; }
        "#;
        parse_php_source(src, None).expect("false !== $pos = foo() inside && should parse");
    }

    #[test]
    fn parse_keyword_as_property_and_method_name() {
        let src = r#"<?php
        class Definition {
            public function setInstanceofConditionals(array $instanceof): static {
                $this->instanceof = $instanceof;
                return $this->class($this->namespace);
            }
        }
        "#;
        parse_php_source(src, None).expect("keywords after -> should parse as members");
    }

    #[test]
    fn parse_trait_use_alias_and_insteadof() {
        let src = r#"<?php
        class ServiceLocator {
            use ServiceLocatorTrait {
                get as private doGet;
                HelloWorld::sayHello insteadof AliasedTalker;
                AliasedTalker::sayHello as sayHelloWorld;
            }
        }
        "#;
        let prog = parse_php_source(src, None).expect("trait adaptations should parse");
        let Some(Stmt::ClassDecl { used_traits, .. }) = prog
            .statements
            .iter()
            .find(|s| matches!(s, Stmt::ClassDecl { name, .. } if name == "ServiceLocator"))
        else {
            panic!("missing class: {prog:?}");
        };
        assert_eq!(used_traits.len(), 1);
        assert_eq!(used_traits[0].adaptations.len(), 3);
    }

    #[test]
    fn not_binds_looser_than_instanceof() {
        let src = r#"<?php !$v instanceof Foo || $x;"#;
        let prog = parse_php_source(src, None).expect("should parse");
        let Stmt::Expr { expr, .. } = &prog.statements[0] else {
            panic!("expected expr: {prog:?}");
        };
        let Expr::Binary {
            op: BinaryOp::BooleanOr,
            left,
            ..
        } = expr
        else {
            panic!("expected || : {expr:?}");
        };
        let Expr::Unary {
            op: UnaryOp::Not,
            expr: inner,
        } = left.as_ref()
        else {
            panic!("expected ! wrapping instanceof: {left:?}");
        };
        assert!(
            matches!(
                inner.as_ref(),
                Expr::Binary {
                    op: BinaryOp::Instanceof,
                    ..
                }
            ),
            "PHP parses !$v instanceof Foo as !($v instanceof Foo), got {inner:?}"
        );
    }
}

#[cfg(test)]
mod byte_literals {
    use super::*;
    #[test]
    fn escapes_and_unicode_are_independent_bytes() {
        let program = parse_php_source(
            r#"<?php echo "\x00\x80\377\u{10FFFF}", '\xff', "\xc3\xa9";"#,
            None,
        )
        .unwrap();
        let Stmt::Echo(items) = &program.statements[0] else {
            panic!()
        };
        let strings: Vec<_> = items
            .iter()
            .map(|item| match item {
                Expr::String(s) => s.as_bytes(),
                _ => panic!(),
            })
            .collect();
        assert_eq!(
            strings,
            [
                b"\x00\x80\xff\xf4\x8f\xbf\xbf".as_slice(),
                br"\xff",
                "é".as_bytes()
            ]
        );
    }
}
