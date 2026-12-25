#![forbid(unsafe_code)]

use crate::ast::*;
use crate::lexer::{Lexer, StringSegment, Token, TokenKind};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

// Parser frames differ substantially across compiler/debug builds. A depth count alone
// cannot protect a small caller stack; check actual stack consumption as well.
#[inline(never)]
fn stack_marker() -> usize {
    let marker = 0u8;
    std::ptr::addr_of!(marker) as usize
}

struct ParseBudget {
    depth: Cell<usize>,
    nodes: Cell<usize>,
    deadline: Instant,
    stack_base: usize,
}
struct DepthGuard(Rc<ParseBudget>);
impl Drop for DepthGuard {
    fn drop(&mut self) {
        self.0.depth.set(self.0.depth.get() - 1);
    }
}
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ParseError {
    #[error("Parse error: syntax error, {message} on line {line}")]
    SyntaxError { message: String, line: u32 },
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    strict_types: bool,
    budget: Rc<ParseBudget>,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            strict_types: false,
            budget: Rc::new(ParseBudget {
                depth: Cell::new(0),
                nodes: Cell::new(0),
                deadline: Instant::now() + Duration::from_secs(30),
                stack_base: stack_marker(),
            }),
        }
    }

    pub fn parse_program(&mut self, file_path: Option<PathBuf>) -> Result<Program, ParseError> {
        let mut statements = Vec::new();
        while !self.is_eof() {
            match self.peek_kind() {
                TokenKind::OpenTag | TokenKind::CloseTag | TokenKind::Semicolon => {
                    self.advance();
                }
                TokenKind::InlineHtml(_) => {
                    if let TokenKind::InlineHtml(html) = self.advance().kind {
                        statements.push(Stmt::InlineHtml(html));
                    }
                }
                TokenKind::OpenTagWithEcho => {
                    self.advance();
                    let mut exprs = Vec::new();
                    if !matches!(self.peek_kind(), TokenKind::CloseTag | TokenKind::Eof) {
                        exprs.push(self.parse_expr()?);
                        while self.eat(&TokenKind::Comma) {
                            exprs.push(self.parse_expr()?);
                        }
                    }
                    self.eat(&TokenKind::Semicolon);
                    self.eat(&TokenKind::CloseTag);
                    statements.push(Stmt::Echo(exprs));
                }
                _ => {
                    let stmt = self.parse_stmt()?;
                    if !matches!(stmt, Stmt::Noop) {
                        statements.push(stmt);
                    }
                }
            }
        }
        Ok(Program {
            file_path,
            strict_types: self.strict_types,
            statements,
        })
    }

    fn enter(&self) -> Result<DepthGuard, ParseError> {
        if stack_marker().abs_diff(self.budget.stack_base) >= 1024 * 1024
            || self.budget.depth.get() >= 256
            || self.budget.nodes.get() >= crate::MAX_TOKENS
            || Instant::now() > self.budget.deadline
            || self.tokens.len() > crate::MAX_TOKENS + 1
        {
            return Err(self.error_here("parse nesting/node/time budget exceeded"));
        }
        self.budget.depth.set(self.budget.depth.get() + 1);
        self.budget.nodes.set(self.budget.nodes.get() + 1);
        Ok(DepthGuard(Rc::clone(&self.budget)))
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        let _guard = self.enter()?;
        self.parse_stmt_inner()
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, ParseError> {
        while matches!(self.peek_kind(), TokenKind::OpenTag) {
            self.advance();
        }
        let line = self.peek().line;
        match self.peek_kind().clone() {
            TokenKind::InlineHtml(html) => {
                self.advance();
                Ok(Stmt::InlineHtml(html))
            }
            TokenKind::OpenTagWithEcho => {
                self.advance();
                let mut exprs = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::CloseTag | TokenKind::Eof) {
                    exprs.push(self.parse_expr()?);
                    while self.eat(&TokenKind::Comma) {
                        exprs.push(self.parse_expr()?);
                    }
                }
                self.eat(&TokenKind::Semicolon);
                self.eat(&TokenKind::CloseTag);
                Ok(Stmt::Echo(exprs))
            }
            TokenKind::CloseTag | TokenKind::Semicolon => {
                self.advance();
                Ok(Stmt::Noop)
            }
            TokenKind::LBrace => {
                let stmts = self.parse_block()?;
                Ok(Stmt::Block(stmts))
            }
            TokenKind::Declare => self.parse_declare_stmt(),
            TokenKind::Namespace => self.parse_namespace_stmt(),
            TokenKind::Use => self.parse_use_stmt(),
            TokenKind::Const => self.parse_const_stmt(),
            TokenKind::Global => self.parse_global_stmt(),
            TokenKind::Unset => self.parse_unset_stmt(),
            TokenKind::Echo => {
                self.advance();
                let mut exprs = vec![self.parse_expr()?];
                while self.eat(&TokenKind::Comma) {
                    exprs.push(self.parse_expr()?);
                }
                self.expect_stmt_end()?;
                Ok(Stmt::Echo(exprs))
            }
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::While => self.parse_while_stmt(),
            TokenKind::Do => self.parse_do_while_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Foreach => self.parse_foreach_stmt(),
            TokenKind::Switch => self.parse_switch_stmt(),
            TokenKind::Try => self.parse_try_stmt(),
            TokenKind::Return => {
                self.advance();
                if self.is_stmt_boundary() {
                    self.expect_stmt_end()?;
                    Ok(Stmt::Return(None))
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    Ok(Stmt::Return(Some(expr)))
                }
            }
            TokenKind::Break => {
                self.advance();
                if self.is_stmt_boundary() {
                    self.expect_stmt_end()?;
                    Ok(Stmt::Break(None))
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    Ok(Stmt::Break(Some(expr)))
                }
            }
            TokenKind::Continue => {
                self.advance();
                if self.is_stmt_boundary() {
                    self.expect_stmt_end()?;
                    Ok(Stmt::Continue(None))
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    Ok(Stmt::Continue(Some(expr)))
                }
            }
            TokenKind::Goto => {
                self.advance();
                let label = self.parse_identifier_or_keyword()?;
                self.expect_stmt_end()?;
                Ok(Stmt::Goto { label, line })
            }
            TokenKind::Ident(_) if matches!(self.peek_n_kind(1), TokenKind::Colon) => {
                let name = self.parse_identifier_or_keyword()?;
                self.advance();
                Ok(Stmt::Label { name, line })
            }
            TokenKind::Throw => {
                self.advance();
                let expr = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::Throw(expr))
            }
            TokenKind::Function => {
                if self.is_named_function_decl() {
                    self.parse_function_decl(Vec::new())
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    Ok(Stmt::Expr { expr, line })
                }
            }
            TokenKind::HashBracket => {
                let attributes = self.parse_attributes()?;
                match self.peek_kind() {
                    TokenKind::Function if self.is_named_function_decl() => {
                        self.parse_function_decl(attributes)
                    }
                    TokenKind::Class
                    | TokenKind::Interface
                    | TokenKind::Trait
                    | TokenKind::Abstract
                    | TokenKind::Final
                    | TokenKind::Readonly
                    | TokenKind::Enum => self.parse_class_like_decl(attributes),
                    _ => Err(self.error_here("attributes must precede a declaration")),
                }
            }
            TokenKind::Enum
                if matches!(
                    self.peek_n_kind(1),
                    TokenKind::DoubleColon | TokenKind::LParen | TokenKind::Backslash
                ) =>
            {
                let expr = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::Expr { expr, line })
            }
            TokenKind::Class
            | TokenKind::Interface
            | TokenKind::Trait
            | TokenKind::Abstract
            | TokenKind::Final
            | TokenKind::Readonly
            | TokenKind::Enum => self.parse_class_like_decl(Vec::new()),
            TokenKind::Static => {
                // Could be `static $a = 1;` or `static function () {}` or `static::foo()`
                if matches!(self.peek_n_kind(1), TokenKind::Variable(_)) {
                    self.parse_static_var_stmt()
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    Ok(Stmt::Expr { expr, line })
                }
            }
            _ => {
                let expr = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::Expr { expr, line })
            }
        }
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.expect(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            if matches!(self.peek_kind(), TokenKind::OpenTag | TokenKind::CloseTag) {
                self.advance();
                continue;
            }
            let stmt = self.parse_stmt()?;
            if !matches!(stmt, Stmt::Noop) {
                stmts.push(stmt);
            }
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt_or_block(&mut self) -> Result<Vec<Stmt>, ParseError> {
        while matches!(self.peek_kind(), TokenKind::OpenTag | TokenKind::CloseTag) {
            self.advance();
        }
        if matches!(self.peek_kind(), TokenKind::LBrace) {
            self.parse_block()
        } else {
            let s = self.parse_stmt()?;
            Ok(vec![s])
        }
    }

    fn parse_declare_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Declare)?;
        self.expect(&TokenKind::LParen)?;
        let mut strict = false;
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
            let key = self.parse_identifier_or_keyword()?;
            self.expect(&TokenKind::Assign)?;
            let val = self.parse_expr()?;
            if key.eq_ignore_ascii_case("strict_types") && val == Expr::Int(1) {
                strict = true;
                self.strict_types = true;
            }
            self.eat(&TokenKind::Comma);
        }
        self.expect(&TokenKind::RParen)?;
        if matches!(self.peek_kind(), TokenKind::LBrace) {
            let body = self.parse_block()?;
            Ok(Stmt::Declare {
                strict_types: strict,
                body: Some(body),
            })
        } else {
            self.expect_stmt_end()?;
            Ok(Stmt::Declare {
                strict_types: strict,
                body: None,
            })
        }
    }

    fn parse_namespace_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Namespace)?;
        let name = if matches!(self.peek_kind(), TokenKind::LBrace | TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_qualified_name()?)
        };
        if matches!(self.peek_kind(), TokenKind::LBrace) {
            let body = self.parse_block()?;
            Ok(Stmt::Namespace {
                name,
                body: Some(body),
            })
        } else {
            self.expect_stmt_end()?;
            Ok(Stmt::Namespace { name, body: None })
        }
    }

    fn parse_use_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Use)?;
        let kind = if self.eat(&TokenKind::Function) {
            ImportKind::Function
        } else if self.eat(&TokenKind::Const) {
            ImportKind::Constant
        } else {
            ImportKind::Class
        };
        let mut imports = Vec::new();
        loop {
            let raw_prefix = self.parse_qualified_name()?;
            let prefix = raw_prefix.trim_start_matches('\\').to_string();
            if self.eat(&TokenKind::Backslash) && self.eat(&TokenKind::LBrace) {
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                    let item_kind = if self.eat(&TokenKind::Function) {
                        ImportKind::Function
                    } else if self.eat(&TokenKind::Const) {
                        ImportKind::Constant
                    } else {
                        kind
                    };
                    let sub = self.parse_qualified_name()?;
                    let full = format!("{prefix}\\{sub}");
                    let alias = if self.eat(&TokenKind::As) {
                        self.parse_identifier_or_keyword()?
                    } else {
                        sub.rsplit('\\').next().unwrap_or(&sub).to_string()
                    };
                    imports.push((item_kind, full, alias));
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RBrace)?;
            } else {
                let alias = if self.eat(&TokenKind::As) {
                    self.parse_identifier_or_keyword()?
                } else {
                    prefix.rsplit('\\').next().unwrap_or(&prefix).to_string()
                };
                imports.push((kind, prefix, alias));
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::Use { imports })
    }

    fn parse_const_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Const)?;
        let mut constants = Vec::new();
        loop {
            let name = self.parse_identifier_or_keyword()?;
            self.expect(&TokenKind::Assign)?;
            let val = self.parse_expr()?;
            constants.push((name, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::ConstDecl { constants })
    }

    fn parse_global_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Global)?;
        let mut vars = Vec::new();
        loop {
            let var = self.expect_variable()?;
            vars.push(var);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::Global { vars })
    }

    fn parse_static_var_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Static)?;
        let mut vars = Vec::new();
        loop {
            let var = self.expect_variable()?;
            let init = if self.eat(&TokenKind::Assign) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            vars.push((var, init));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::StaticVar { vars })
    }

    fn parse_unset_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Unset)?;
        self.expect(&TokenKind::LParen)?;
        let mut targets = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
            targets.push(self.parse_expr()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        self.expect_stmt_end()?;
        Ok(Stmt::Unset { targets })
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::If)?;
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;

        // Alternative syntax `if (...): ... endif;`
        if self.eat(&TokenKind::Colon) {
            let then_branch =
                self.parse_until_tokens(&[TokenKind::Elseif, TokenKind::Else, TokenKind::Endif])?;
            let mut elseif_branches = Vec::new();
            while self.eat(&TokenKind::Elseif) {
                self.expect(&TokenKind::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                self.expect(&TokenKind::Colon)?;
                let body = self.parse_until_tokens(&[
                    TokenKind::Elseif,
                    TokenKind::Else,
                    TokenKind::Endif,
                ])?;
                elseif_branches.push((cond, body));
            }
            let else_branch = if self.eat(&TokenKind::Else) {
                self.expect(&TokenKind::Colon)?;
                Some(self.parse_until_tokens(&[TokenKind::Endif])?)
            } else {
                None
            };
            self.expect(&TokenKind::Endif)?;
            self.expect_stmt_end()?;
            return Ok(Stmt::If {
                condition,
                then_branch,
                elseif_branches,
                else_branch,
            });
        }

        let then_branch = self.parse_stmt_or_block()?;
        let mut elseif_branches = Vec::new();
        let mut else_branch = None;

        loop {
            while matches!(self.peek_kind(), TokenKind::OpenTag | TokenKind::CloseTag) {
                self.advance();
            }
            if self.eat(&TokenKind::Elseif) {
                self.expect(&TokenKind::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                let body = self.parse_stmt_or_block()?;
                elseif_branches.push((cond, body));
            } else if self.eat(&TokenKind::Else) {
                if matches!(self.peek_kind(), TokenKind::If) {
                    // `else if (...)`
                    self.advance();
                    self.expect(&TokenKind::LParen)?;
                    let cond = self.parse_expr()?;
                    self.expect(&TokenKind::RParen)?;
                    let body = self.parse_stmt_or_block()?;
                    elseif_branches.push((cond, body));
                } else {
                    else_branch = Some(self.parse_stmt_or_block()?);
                    break;
                }
            } else {
                break;
            }
        }

        Ok(Stmt::If {
            condition,
            then_branch,
            elseif_branches,
            else_branch,
        })
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::While)?;
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        if self.eat(&TokenKind::Colon) {
            let body = self.parse_until_tokens(&[TokenKind::Endwhile])?;
            self.expect(&TokenKind::Endwhile)?;
            self.expect_stmt_end()?;
            Ok(Stmt::While { condition, body })
        } else {
            let body = self.parse_stmt_or_block()?;
            Ok(Stmt::While { condition, body })
        }
    }

    fn parse_do_while_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Do)?;
        let body = self.parse_stmt_or_block()?;
        self.expect(&TokenKind::While)?;
        self.expect(&TokenKind::LParen)?;
        let condition = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        self.expect_stmt_end()?;
        Ok(Stmt::DoWhile { body, condition })
    }

    fn parse_for_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::For)?;
        self.expect(&TokenKind::LParen)?;
        let mut init = Vec::new();
        if !matches!(self.peek_kind(), TokenKind::Semicolon) {
            init.push(self.parse_expr()?);
            while self.eat(&TokenKind::Comma) {
                init.push(self.parse_expr()?);
            }
        }
        self.expect(&TokenKind::Semicolon)?;
        let mut condition = Vec::new();
        if !matches!(self.peek_kind(), TokenKind::Semicolon) {
            condition.push(self.parse_expr()?);
            while self.eat(&TokenKind::Comma) {
                condition.push(self.parse_expr()?);
            }
        }
        self.expect(&TokenKind::Semicolon)?;
        let mut update = Vec::new();
        if !matches!(self.peek_kind(), TokenKind::RParen) {
            update.push(self.parse_expr()?);
            while self.eat(&TokenKind::Comma) {
                update.push(self.parse_expr()?);
            }
        }
        self.expect(&TokenKind::RParen)?;
        let body = if self.eat(&TokenKind::Colon) {
            let b = self.parse_until_tokens(&[TokenKind::Endfor])?;
            self.expect(&TokenKind::Endfor)?;
            self.expect_stmt_end()?;
            b
        } else {
            self.parse_stmt_or_block()?
        };
        Ok(Stmt::For {
            init,
            condition,
            update,
            body,
        })
    }

    fn parse_foreach_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Foreach)?;
        self.expect(&TokenKind::LParen)?;
        let iterable = self.parse_expr()?;
        self.expect(&TokenKind::As)?;
        let mut by_ref = self.eat(&TokenKind::Ampersand);
        let first = self.parse_expr()?;
        let (key_var, value_var) = if self.eat(&TokenKind::DoubleArrow) {
            by_ref = self.eat(&TokenKind::Ampersand);
            let val = self.parse_expr()?;
            (Some(first), val)
        } else {
            (None, first)
        };
        self.expect(&TokenKind::RParen)?;
        let body = if self.eat(&TokenKind::Colon) {
            let b = self.parse_until_tokens(&[TokenKind::Endforeach])?;
            self.expect(&TokenKind::Endforeach)?;
            self.expect_stmt_end()?;
            b
        } else {
            self.parse_stmt_or_block()?
        };
        Ok(Stmt::Foreach {
            iterable,
            key_var,
            value_var,
            by_ref,
            body,
        })
    }

    fn parse_switch_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Switch)?;
        self.expect(&TokenKind::LParen)?;
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        let alt_syntax = self.eat(&TokenKind::Colon);
        if !alt_syntax {
            self.expect(&TokenKind::LBrace)?;
        }
        let mut cases = Vec::new();
        while !self.is_eof() {
            while matches!(
                self.peek_kind(),
                TokenKind::OpenTag | TokenKind::CloseTag | TokenKind::InlineHtml(_)
            ) {
                if let TokenKind::InlineHtml(s) = self.peek_kind() {
                    if s.as_bytes().trim_ascii().is_empty() {
                        self.advance();
                        continue;
                    }
                } else {
                    self.advance();
                    continue;
                }
                break;
            }
            if (!alt_syntax && matches!(self.peek_kind(), TokenKind::RBrace))
                || (alt_syntax && matches!(self.peek_kind(), TokenKind::Endswitch))
            {
                break;
            }
            let condition = if self.eat(&TokenKind::Case) {
                let c = self.parse_expr()?;
                if !self.eat(&TokenKind::Colon) {
                    self.expect(&TokenKind::Semicolon)?;
                }
                Some(c)
            } else if self.eat(&TokenKind::Default) {
                if !self.eat(&TokenKind::Colon) {
                    self.expect(&TokenKind::Semicolon)?;
                }
                None
            } else {
                return Err(self.error_here("expected 'case' or 'default' in switch"));
            };
            // Template tags may occur immediately before the next case or the
            // closing brace. Check terminators after consuming those tags, as
            // for other alternative-syntax statement lists.
            let body = self.parse_until_tokens(&[
                TokenKind::Case,
                TokenKind::Default,
                TokenKind::RBrace,
                TokenKind::Endswitch,
            ])?;
            cases.push(SwitchCase { condition, body });
        }
        if alt_syntax {
            self.expect(&TokenKind::Endswitch)?;
            self.expect_stmt_end()?;
        } else {
            self.expect(&TokenKind::RBrace)?;
        }
        Ok(Stmt::Switch { expr, cases })
    }

    fn parse_try_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(&TokenKind::Try)?;
        let body = self.parse_block()?;
        let mut catches = Vec::new();
        while self.eat(&TokenKind::Catch) {
            self.expect(&TokenKind::LParen)?;
            let mut types = vec![self.parse_qualified_name()?];
            while self.eat(&TokenKind::Pipe) {
                types.push(self.parse_qualified_name()?);
            }
            let var = if let TokenKind::Variable(v) = self.peek_kind().clone() {
                self.advance();
                Some(v)
            } else {
                None
            };
            self.expect(&TokenKind::RParen)?;
            let catch_body = self.parse_block()?;
            catches.push(CatchClause {
                types,
                var,
                body: catch_body,
            });
        }
        let finally_body = if self.eat(&TokenKind::Finally) {
            Some(self.parse_block()?)
        } else {
            None
        };
        Ok(Stmt::Try {
            body,
            catches,
            finally_body,
        })
    }

    fn is_named_function_decl(&self) -> bool {
        let mut offset = 1;
        if matches!(self.peek_n_kind(offset), TokenKind::Ampersand) {
            offset += 1;
        }
        !matches!(self.peek_n_kind(offset), TokenKind::LParen)
    }

    fn parse_function_decl(&mut self, attributes: Vec<Attribute>) -> Result<Stmt, ParseError> {
        let line = self.peek().line;
        self.expect(&TokenKind::Function)?;
        let returns_reference = self.eat(&TokenKind::Ampersand);
        let name = self.parse_identifier_or_keyword()?;
        let params = self.parse_param_list()?;
        let return_type = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type_hint()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(Stmt::FunctionDecl {
            returns_reference,
            name,
            params: Arc::new(params),
            return_type,
            body: Arc::new(body),
            line,
            attributes,
        })
    }

    fn parse_class_like_decl(&mut self, attributes: Vec<Attribute>) -> Result<Stmt, ParseError> {
        self.parse_class_like_decl_inner(attributes, false)
            .map(|(stmt, _)| stmt)
    }

    fn parse_class_like_decl_inner(
        &mut self,
        attributes: Vec<Attribute>,
        anonymous: bool,
    ) -> Result<(Stmt, Vec<CallArg>), ParseError> {
        let line = self.peek().line;
        let mut is_abstract = false;
        let mut is_final = false;
        let mut is_interface = false;
        let mut is_trait = false;
        let mut is_enum = false;

        loop {
            match self.peek_kind() {
                TokenKind::Abstract => {
                    is_abstract = true;
                    self.advance();
                }
                TokenKind::Final => {
                    is_final = true;
                    self.advance();
                }
                TokenKind::Readonly => {
                    self.advance();
                }
                _ => break,
            }
        }

        match self.peek_kind() {
            TokenKind::Class => {
                self.advance();
            }
            TokenKind::Interface => {
                is_interface = true;
                self.advance();
            }
            TokenKind::Trait => {
                is_trait = true;
                self.advance();
            }
            TokenKind::Enum => {
                is_enum = true;
                self.advance();
            }
            _ => return Err(self.error_here("expected class, interface, trait, or enum")),
        }

        let name = if anonymous {
            String::new()
        } else {
            self.parse_identifier_or_keyword()?
        };
        let mut ctor_args = Vec::new();
        if anonymous && matches!(self.peek_kind(), TokenKind::LParen) {
            ctor_args = self.parse_call_args()?;
        }
        let mut extends = None;
        let mut implements = Vec::new();
        let mut enum_backing = None;

        if is_enum && self.eat(&TokenKind::Colon) {
            enum_backing = Some(self.parse_type_hint()?);
        }

        if self.eat(&TokenKind::Extends) {
            let first = self.parse_qualified_name()?;
            extends = Some(first);
            while self.eat(&TokenKind::Comma) {
                implements.push(self.parse_qualified_name()?);
            }
        }

        if self.eat(&TokenKind::Implements) {
            implements.push(self.parse_qualified_name()?);
            while self.eat(&TokenKind::Comma) {
                implements.push(self.parse_qualified_name()?);
            }
        }

        self.expect(&TokenKind::LBrace)?;

        let mut used_traits = Vec::new();
        let mut constants = Vec::new();
        let mut properties = Vec::new();
        let mut methods = Vec::new();
        let mut enum_cases = Vec::new();

        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            if matches!(self.peek_kind(), TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let member_attrs = self.parse_attributes()?;
            if self.eat(&TokenKind::Use) {
                used_traits.push(self.parse_trait_use()?);
                continue;
            }

            let mut visibility = Visibility::Public;
            let mut is_static = false;
            let mut is_readonly = false;
            let mut method_abstract = is_interface;
            let mut method_final = false;

            loop {
                match self.peek_kind() {
                    TokenKind::Public => {
                        visibility = Visibility::Public;
                        self.advance();
                    }
                    TokenKind::Protected => {
                        visibility = Visibility::Protected;
                        self.advance();
                    }
                    TokenKind::Private => {
                        visibility = Visibility::Private;
                        self.advance();
                    }
                    TokenKind::Static => {
                        is_static = true;
                        self.advance();
                    }
                    TokenKind::Readonly => {
                        is_readonly = true;
                        self.advance();
                    }
                    TokenKind::Abstract => {
                        method_abstract = true;
                        self.advance();
                    }
                    TokenKind::Final => {
                        method_final = true;
                        self.advance();
                    }
                    _ => break,
                }
            }

            if is_enum && matches!(self.peek_kind(), TokenKind::Case) {
                self.advance();
                let case_name = self.parse_identifier_or_keyword()?;
                let value = if self.eat(&TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                enum_cases.push(EnumCaseDecl {
                    name: case_name,
                    value,
                    attributes: member_attrs,
                });
                self.expect_stmt_end()?;
                continue;
            }

            if self.eat(&TokenKind::Const) {
                // Optional PHP 8.3 typed class constant `public const string FOO = 'bar'`
                let type_hint = if !matches!(self.peek_n_kind(1), TokenKind::Assign) {
                    Some(self.parse_type_hint()?)
                } else {
                    None
                };
                loop {
                    let const_name = self.parse_identifier_or_keyword()?;
                    self.expect(&TokenKind::Assign)?;
                    let value = self.parse_expr()?;
                    constants.push(ClassConstDecl {
                        is_final: method_final,
                        type_hint: type_hint.clone(),
                        name: const_name,
                        visibility,
                        value,
                        attributes: member_attrs.clone(),
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect_stmt_end()?;
                continue;
            }

            if self.eat(&TokenKind::Function) {
                let m_line = self.peek().line;
                let returns_reference = self.eat(&TokenKind::Ampersand);
                let method_name = self.parse_identifier_or_keyword()?;
                let params = self.parse_param_list()?;
                // Handle PHP 8 constructor property promotion
                if method_name.eq_ignore_ascii_case("__construct") {
                    for p in &params {
                        if let Some(vis) = p.promoted_visibility {
                            properties.push(PropertyDecl {
                                name: p.name.clone(),
                                visibility: vis,
                                is_static: false,
                                is_readonly: p.readonly,
                                type_hint: p.type_hint.clone(),
                                default: None,
                                attributes: p.attributes.clone(),
                            });
                        }
                    }
                }
                let return_type = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type_hint()?)
                } else {
                    None
                };
                let body = if method_abstract || self.eat(&TokenKind::Semicolon) {
                    None
                } else {
                    Some(self.parse_block()?)
                };
                methods.push(MethodDecl {
                    returns_reference,
                    name: method_name,
                    visibility,
                    is_static,
                    is_abstract: method_abstract,
                    is_final: method_final,
                    params: Arc::new(params),
                    return_type,
                    body: body.map(Arc::new),
                    line: m_line,
                    attributes: member_attrs,
                });
                continue;
            }

            // Property declaration
            let type_hint = if matches!(self.peek_kind(), TokenKind::Variable(_)) {
                None
            } else {
                Some(self.parse_type_hint()?)
            };
            loop {
                let prop_name = self.expect_variable()?;
                let default = if self.eat(&TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                properties.push(PropertyDecl {
                    name: prop_name,
                    visibility,
                    is_static,
                    is_readonly,
                    type_hint: type_hint.clone(),
                    default,
                    attributes: member_attrs.clone(),
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect_stmt_end()?;
        }

        self.expect(&TokenKind::RBrace)?;
        Ok((
            Stmt::ClassDecl {
                name,
                is_abstract,
                is_final,
                is_interface,
                is_trait,
                is_enum,
                enum_backing,
                extends,
                implements,
                used_traits,
                constants,
                properties,
                methods,
                enum_cases,
                line,
                attributes,
            },
            ctor_args,
        ))
    }

    fn parse_trait_use(&mut self) -> Result<TraitUse, ParseError> {
        let mut traits = vec![self.parse_qualified_name()?];
        while self.eat(&TokenKind::Comma) {
            traits.push(self.parse_qualified_name()?);
        }
        let adaptations = if matches!(self.peek_kind(), TokenKind::LBrace) {
            self.parse_trait_adaptations()?
        } else {
            self.expect_stmt_end()?;
            Vec::new()
        };
        Ok(TraitUse {
            traits,
            adaptations,
        })
    }

    fn parse_trait_adaptations(&mut self) -> Result<Vec<TraitAdaptation>, ParseError> {
        self.expect(&TokenKind::LBrace)?;
        let mut adaptations = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            if matches!(self.peek_kind(), TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            let first = self.parse_qualified_name()?;
            let (trait_name, method) = if self.eat(&TokenKind::DoubleColon) {
                (Some(first), self.parse_identifier_or_keyword()?)
            } else {
                (None, first)
            };
            let instead = matches!(self.peek_kind(), TokenKind::Ident(s) if s.eq_ignore_ascii_case("insteadof"));
            if instead {
                self.advance();
                let Some(trait_name) = trait_name else {
                    return Err(self.error_here("insteadof requires Trait::method"));
                };
                let mut instead_of = vec![self.parse_qualified_name()?];
                while self.eat(&TokenKind::Comma) {
                    instead_of.push(self.parse_qualified_name()?);
                }
                self.expect_stmt_end()?;
                adaptations.push(TraitAdaptation::InsteadOf {
                    trait_name,
                    method,
                    instead_of,
                });
                continue;
            }
            self.expect(&TokenKind::As)?;
            let visibility = match self.peek_kind() {
                TokenKind::Public => {
                    self.advance();
                    Some(Visibility::Public)
                }
                TokenKind::Protected => {
                    self.advance();
                    Some(Visibility::Protected)
                }
                TokenKind::Private => {
                    self.advance();
                    Some(Visibility::Private)
                }
                _ => None,
            };
            let alias = if matches!(
                self.peek_kind(),
                TokenKind::Semicolon | TokenKind::RBrace | TokenKind::CloseTag
            ) {
                None
            } else {
                Some(self.parse_identifier_or_keyword()?)
            };
            self.expect_stmt_end()?;
            adaptations.push(TraitAdaptation::Alias {
                trait_name,
                method,
                alias,
                visibility,
            });
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(adaptations)
    }

    fn parse_attributes(&mut self) -> Result<Vec<Attribute>, ParseError> {
        let mut attrs = Vec::new();
        while self.eat(&TokenKind::HashBracket) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBracket) {
                let name = self.parse_qualified_name()?;
                let args = if matches!(self.peek_kind(), TokenKind::LParen) {
                    self.parse_call_args()?
                } else {
                    Vec::new()
                };
                attrs.push(Attribute { name, args });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBracket)?;
        }
        Ok(attrs)
    }

    fn parse_param_list(&mut self) -> Result<Vec<Param>, ParseError> {
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
            let attributes = self.parse_attributes()?;
            let mut promoted_visibility = None;
            let mut readonly = false;
            loop {
                match self.peek_kind() {
                    TokenKind::Public => {
                        promoted_visibility = Some(Visibility::Public);
                        self.advance();
                    }
                    TokenKind::Protected => {
                        promoted_visibility = Some(Visibility::Protected);
                        self.advance();
                    }
                    TokenKind::Private => {
                        promoted_visibility = Some(Visibility::Private);
                        self.advance();
                    }
                    TokenKind::Readonly => {
                        readonly = true;
                        self.advance();
                    }
                    _ => break,
                }
            }

            let type_hint = if matches!(
                self.peek_kind(),
                TokenKind::Variable(_) | TokenKind::Ampersand | TokenKind::Ellipsis
            ) {
                None
            } else {
                Some(self.parse_type_hint()?)
            };

            let by_ref = self.eat(&TokenKind::Ampersand);
            let variadic = self.eat(&TokenKind::Ellipsis);
            let name = self.expect_variable()?;
            let default = if self.eat(&TokenKind::Assign) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            params.push(Param {
                name,
                type_hint,
                by_ref,
                variadic,
                default,
                promoted_visibility,
                readonly,
                attributes,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(params)
    }

    fn parse_type_hint(&mut self) -> Result<String, ParseError> {
        let _guard = self.enter()?;
        let mut out = String::new();
        if self.eat(&TokenKind::Question) {
            out.push('?');
        }
        out.push_str(&self.parse_type_atom()?);
        loop {
            if self.eat(&TokenKind::Pipe) {
                out.push('|');
                out.push_str(&self.parse_type_atom()?);
            } else if matches!(self.peek_kind(), TokenKind::Ampersand)
                && !matches!(
                    self.peek_n_kind(1),
                    TokenKind::Variable(_) | TokenKind::Ellipsis
                )
            {
                self.advance();
                out.push('&');
                out.push_str(&self.parse_type_atom()?);
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn parse_type_atom(&mut self) -> Result<String, ParseError> {
        if self.eat(&TokenKind::LParen) {
            let inner = self.parse_type_hint()?;
            self.expect(&TokenKind::RParen)?;
            return Ok(format!("({inner})"));
        }
        Ok(match self.peek_kind().clone() {
            TokenKind::Array => {
                self.advance();
                "array".to_string()
            }
            TokenKind::Function => {
                self.advance();
                "callable".to_string()
            }
            TokenKind::Static => {
                self.advance();
                "static".to_string()
            }
            TokenKind::Null => {
                self.advance();
                "null".to_string()
            }
            TokenKind::False => {
                self.advance();
                "false".to_string()
            }
            TokenKind::True => {
                self.advance();
                "true".to_string()
            }
            _ => self.parse_qualified_name()?,
        })
    }

    fn parse_until_tokens(&mut self, stop_tokens: &[TokenKind]) -> Result<Vec<Stmt>, ParseError> {
        let mut stmts = Vec::new();
        while !self.is_eof() {
            while matches!(self.peek_kind(), TokenKind::OpenTag | TokenKind::CloseTag) {
                self.advance();
            }
            if self.is_eof() || stop_tokens.iter().any(|t| t == self.peek_kind()) {
                break;
            }
            let s = self.parse_stmt()?;
            if !matches!(s, Stmt::Noop) {
                stmts.push(s);
            }
        }
        Ok(stmts)
    }

    // --- Expression Parser (Precedence Climbing) ---

    pub fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_expr_bp(0)
    }

    /// PHP "designator": an expression that may be followed by assignment
    /// (`a ? b : c = d` binds as `a ? b : (c = d)`).
    fn parse_designator(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let expr = self.parse_expr_bp(min_bp)?;
        if let Some(assign_op) = self.peek_assign_op()
            && is_php_assignable(&expr)
        {
            self.advance();
            let by_ref = assign_op == AssignOp::Assign && self.eat(&TokenKind::Ampersand);
            let final_op = if by_ref {
                AssignOp::AssignRef
            } else {
                assign_op
            };
            let value = self.parse_expr_bp(if by_ref { 190 } else { 24 })?;
            return Ok(nest_assign(expr, final_op, value));
        }
        Ok(expr)
    }

    fn parse_expr_bp(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let _guard = self.enter()?;
        self.parse_expr_bp_inner(min_bp)
    }

    fn parse_expr_bp_inner(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_prefix_expr()?;

        let mut chain = 0;
        loop {
            chain += 1;
            if chain > 128 {
                return Err(self.error_here("expression chain budget exceeded"));
            }
            let line = self.peek().line;
            // Postfix operators (highest precedence: 190)
            if min_bp <= 190 {
                match self.peek_kind() {
                    TokenKind::LParen => {
                        if self.eat_first_class_call() {
                            lhs = Expr::FirstClassCallable {
                                target: Box::new(lhs),
                                line,
                            };
                        } else {
                            let args = self.parse_call_args()?;
                            lhs = Expr::FunctionCall {
                                callee: Box::new(lhs),
                                args,
                                line,
                            };
                        }
                        continue;
                    }
                    TokenKind::LBracket => {
                        self.advance();
                        let index = if matches!(self.peek_kind(), TokenKind::RBracket) {
                            None
                        } else {
                            Some(Box::new(self.parse_expr()?))
                        };
                        self.expect(&TokenKind::RBracket)?;
                        lhs = Expr::ArrayDimFetch {
                            target: Box::new(lhs),
                            index,
                        };
                        continue;
                    }
                    TokenKind::Arrow | TokenKind::NullsafeArrow => {
                        let nullsafe = matches!(self.peek_kind(), TokenKind::NullsafeArrow);
                        self.advance();
                        let member = if self.eat(&TokenKind::LBrace) {
                            let e = self.parse_expr()?;
                            self.expect(&TokenKind::RBrace)?;
                            e
                        } else if let TokenKind::Variable(v) = self.peek_kind().clone() {
                            self.advance();
                            Expr::Variable(v)
                        } else {
                            let ident = self.parse_identifier_or_keyword()?;
                            Expr::String(ident.into())
                        };
                        if self.eat_first_class_call() {
                            lhs = Expr::FirstClassCallable {
                                target: Box::new(Expr::MethodCall {
                                    target: Box::new(lhs),
                                    method: Box::new(member),
                                    args: Vec::new(),
                                    nullsafe,
                                    line,
                                }),
                                line,
                            };
                        } else if matches!(self.peek_kind(), TokenKind::LParen) {
                            let args = self.parse_call_args()?;
                            lhs = Expr::MethodCall {
                                target: Box::new(lhs),
                                method: Box::new(member),
                                args,
                                nullsafe,
                                line,
                            };
                        } else {
                            lhs = Expr::PropertyFetch {
                                target: Box::new(lhs),
                                property: Box::new(member),
                                nullsafe,
                            };
                        }
                        continue;
                    }
                    TokenKind::DoubleColon => {
                        self.advance();
                        if self.eat(&TokenKind::LBrace) {
                            let member = self.parse_expr()?;
                            self.expect(&TokenKind::RBrace)?;
                            if self.eat_first_class_call() {
                                lhs = Expr::FirstClassCallable {
                                    target: Box::new(Expr::StaticCall {
                                        class: Box::new(lhs),
                                        method: Box::new(member),
                                        args: Vec::new(),
                                        line,
                                    }),
                                    line,
                                };
                            } else if matches!(self.peek_kind(), TokenKind::LParen) {
                                let args = self.parse_call_args()?;
                                lhs = Expr::StaticCall {
                                    class: Box::new(lhs),
                                    method: Box::new(member),
                                    args,
                                    line,
                                };
                            } else {
                                lhs = Expr::DynamicClassConstant {
                                    class: Box::new(lhs),
                                    name: Box::new(member),
                                };
                            }
                        } else if let TokenKind::Variable(v) = self.peek_kind().clone() {
                            self.advance();
                            if self.eat_first_class_call() {
                                lhs = Expr::FirstClassCallable {
                                    target: Box::new(Expr::StaticCall {
                                        class: Box::new(lhs),
                                        method: Box::new(Expr::Variable(v)),
                                        args: Vec::new(),
                                        line,
                                    }),
                                    line,
                                };
                            } else if matches!(self.peek_kind(), TokenKind::LParen) {
                                let args = self.parse_call_args()?;
                                lhs = Expr::StaticCall {
                                    class: Box::new(lhs),
                                    method: Box::new(Expr::Variable(v)),
                                    args,
                                    line,
                                };
                            } else {
                                lhs = Expr::StaticProperty {
                                    class: Box::new(lhs),
                                    property: v,
                                };
                            }
                        } else {
                            let member = self.parse_identifier_or_keyword()?;
                            if self.eat_first_class_call() {
                                lhs = Expr::FirstClassCallable {
                                    target: Box::new(Expr::StaticCall {
                                        class: Box::new(lhs),
                                        method: Box::new(Expr::String(member.into())),
                                        args: Vec::new(),
                                        line,
                                    }),
                                    line,
                                };
                            } else if matches!(self.peek_kind(), TokenKind::LParen) {
                                let args = self.parse_call_args()?;
                                lhs = Expr::StaticCall {
                                    class: Box::new(lhs),
                                    method: Box::new(Expr::String(member.into())),
                                    args,
                                    line,
                                };
                            } else {
                                lhs = Expr::ClassConstant {
                                    class: Box::new(lhs),
                                    name: member,
                                };
                            }
                        }
                        continue;
                    }
                    TokenKind::Inc => {
                        self.advance();
                        lhs = Expr::Unary {
                            op: UnaryOp::PostInc,
                            expr: Box::new(lhs),
                        };
                        continue;
                    }
                    TokenKind::Dec => {
                        self.advance();
                        lhs = Expr::Unary {
                            op: UnaryOp::PostDec,
                            expr: Box::new(lhs),
                        };
                        continue;
                    }
                    _ => {}
                }
            }

            // Assignment operators (right-associative, bp 25 -> 24).
            // Skip when the LHS is not assignable (`false !== $pos = …` is
            // handled by the binary designator fold below).
            if let Some(assign_op) = self.peek_assign_op() {
                if 25 < min_bp {
                    break;
                }
                if !is_php_assignable(&lhs) {
                    break;
                }
                self.advance();
                let by_ref = assign_op == AssignOp::Assign && self.eat(&TokenKind::Ampersand);
                let final_op = if by_ref {
                    AssignOp::AssignRef
                } else {
                    assign_op
                };
                let rhs = self.parse_expr_bp(if by_ref { 190 } else { 24 })?;
                lhs = nest_assign(lhs, final_op, rhs);
                continue;
            }

            // Ternary `? :` and Elvis `?:` (bp 30)
            if matches!(self.peek_kind(), TokenKind::Question) {
                if 30 < min_bp {
                    break;
                }
                self.advance();
                if self.eat(&TokenKind::Colon) {
                    // Elvis `$a ?: $b`
                    let else_expr = self.parse_designator(30)?;
                    lhs = Expr::Ternary {
                        condition: Box::new(lhs),
                        then_expr: None,
                        else_expr: Box::new(else_expr),
                    };
                } else {
                    let then_expr = self.parse_expr()?;
                    self.expect(&TokenKind::Colon)?;
                    let else_expr = self.parse_designator(30)?;
                    lhs = Expr::Ternary {
                        condition: Box::new(lhs),
                        then_expr: Some(Box::new(then_expr)),
                        else_expr: Box::new(else_expr),
                    };
                }
                continue;
            }

            // Binary operators. The right operand is a "designator" (PHP grammar):
            // a full expression at this level, optionally followed by one
            // assignment applied to it. `a OP b = c` binds as `a OP (b = c)`.
            if let Some((op, l_bp, r_bp)) = self.peek_binary_op() {
                if l_bp < min_bp {
                    break;
                }
                self.advance();
                let mut rhs = if op == BinaryOp::Instanceof {
                    self.parse_class_ref_expr()?
                } else {
                    self.parse_expr_bp(r_bp)?
                };
                if let Some(assign_op) = self.peek_assign_op()
                    && is_php_assignable(&rhs)
                {
                    self.advance();
                    let by_ref = assign_op == AssignOp::Assign && self.eat(&TokenKind::Ampersand);
                    let final_op = if by_ref {
                        AssignOp::AssignRef
                    } else {
                        assign_op
                    };
                    let value = self.parse_expr_bp(if by_ref { 190 } else { 24 })?;
                    rhs = nest_assign(rhs, final_op, value);
                }
                lhs = Expr::Binary {
                    op,
                    left: Box::new(lhs),
                    right: Box::new(rhs),
                };
                continue;
            }

            break;
        }

        Ok(lhs)
    }

    fn parse_prefix_expr(&mut self) -> Result<Expr, ParseError> {
        let line = self.peek().line;
        match self.peek_kind().clone() {
            TokenKind::Eval => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let code = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Ok(Expr::Eval(Box::new(code)))
            }
            TokenKind::Null => {
                self.advance();
                Ok(Expr::Null)
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            TokenKind::IntLiteral(i) => {
                self.advance();
                Ok(Expr::Int(i))
            }
            TokenKind::FloatLiteral(f) => {
                self.advance();
                Ok(Expr::Float(Arc::from(f)))
            }
            TokenKind::StringLiteral(s) => {
                self.advance();
                Ok(Expr::String(s))
            }
            TokenKind::InterpolatedString(segments) => {
                self.advance();
                let mut parts = Vec::with_capacity(segments.len());
                for seg in segments {
                    match seg {
                        StringSegment::Literal(lit) => parts.push(Expr::String(lit)),
                        StringSegment::Variable(v) => parts.push(Expr::Variable(v)),
                        StringSegment::ExprSource(src) => {
                            let mut sub_lex = Lexer::new_php_mode(&src, line);
                            let toks = sub_lex.tokenize().map_err(|e| ParseError::SyntaxError {
                                message: e.to_string(),
                                line,
                            })?;
                            let mut sub_parser = Parser::new(toks);
                            sub_parser.budget = Rc::clone(&self.budget);
                            parts.push(sub_parser.parse_expr()?);
                        }
                    }
                }
                Ok(Expr::InterpolatedString(parts))
            }
            TokenKind::MagicDir => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Dir))
            }
            TokenKind::MagicFile => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::File))
            }
            TokenKind::MagicLine => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Line(line)))
            }
            TokenKind::MagicClass => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Class))
            }
            TokenKind::MagicMethod => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Method))
            }
            TokenKind::MagicFunction => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Function))
            }
            TokenKind::MagicNamespace => {
                self.advance();
                Ok(Expr::MagicConst(MagicConst::Namespace))
            }
            TokenKind::Variable(v) => {
                self.advance();
                Ok(Expr::Variable(v))
            }
            TokenKind::Dollar => {
                self.advance();
                if self.eat(&TokenKind::LBrace) {
                    let inner = self.parse_expr()?;
                    self.expect(&TokenKind::RBrace)?;
                    Ok(Expr::VariableVariable(Box::new(inner)))
                } else {
                    let inner = self.parse_expr_bp(180)?;
                    Ok(Expr::VariableVariable(Box::new(inner)))
                }
            }
            TokenKind::Plus => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Plus,
                    expr: Box::new(e),
                })
            }
            TokenKind::Minus => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(e),
                })
            }
            TokenKind::Bang => {
                self.advance();
                // PHP: `instanceof` binds tighter than `!`, unlike other unaries.
                // `!$v instanceof T` is `!($v instanceof T)`; `!$a * $b` stays `(!$a) * $b`.
                let e = self.parse_expr_bp(160)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(e),
                })
            }
            TokenKind::Tilde => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::BitwiseNot,
                    expr: Box::new(e),
                })
            }
            TokenKind::At => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Silence,
                    expr: Box::new(e),
                })
            }
            TokenKind::Inc => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::PreInc,
                    expr: Box::new(e),
                })
            }
            TokenKind::Dec => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Unary {
                    op: UnaryOp::PreDec,
                    expr: Box::new(e),
                })
            }
            TokenKind::Cast(kind) => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Cast {
                    kind,
                    expr: Box::new(e),
                })
            }
            TokenKind::Clone => {
                self.advance();
                let e = self.parse_expr_bp(170)?;
                Ok(Expr::Clone(Box::new(e)))
            }
            TokenKind::Throw => {
                self.advance();
                let e = self.parse_expr_bp(20)?;
                Ok(Expr::Throw(Box::new(e)))
            }
            TokenKind::Print => {
                self.advance();
                let e = self.parse_expr_bp(22)?;
                Ok(Expr::Print(Box::new(e)))
            }
            TokenKind::Require
            | TokenKind::RequireOnce
            | TokenKind::Include
            | TokenKind::IncludeOnce => {
                let kind = match self.advance().kind {
                    TokenKind::Require => IncludeKind::Require,
                    TokenKind::RequireOnce => IncludeKind::RequireOnce,
                    TokenKind::Include => IncludeKind::Include,
                    _ => IncludeKind::IncludeOnce,
                };
                let path = self.parse_expr_bp(20)?;
                Ok(Expr::Include {
                    kind,
                    path: Box::new(path),
                    line,
                })
            }
            TokenKind::Isset => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let mut exprs = Vec::new();
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                    exprs.push(self.parse_expr()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen)?;
                Ok(Expr::Isset(exprs))
            }
            TokenKind::Empty => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Ok(Expr::Empty(Box::new(expr)))
            }
            TokenKind::Exit => {
                self.advance();
                if self.eat(&TokenKind::LParen) {
                    if self.eat(&TokenKind::RParen) {
                        Ok(Expr::Exit(None))
                    } else {
                        let e = self.parse_expr()?;
                        self.expect(&TokenKind::RParen)?;
                        Ok(Expr::Exit(Some(Box::new(e))))
                    }
                } else {
                    Ok(Expr::Exit(None))
                }
            }
            TokenKind::Yield => self.parse_yield_expr(),
            TokenKind::New => {
                self.advance();
                let anon_attrs = if matches!(self.peek_kind(), TokenKind::HashBracket) {
                    self.parse_attributes()?
                } else {
                    Vec::new()
                };
                if matches!(
                    self.peek_kind(),
                    TokenKind::Class | TokenKind::Abstract | TokenKind::Final | TokenKind::Readonly
                ) {
                    let (decl, args) = self.parse_class_like_decl_inner(anon_attrs, true)?;
                    return Ok(Expr::AnonymousClass {
                        decl: Box::new(decl),
                        args,
                        line,
                    });
                }
                let class = self.parse_class_ref_expr()?;
                let args = if matches!(self.peek_kind(), TokenKind::LParen) {
                    self.parse_call_args()?
                } else {
                    Vec::new()
                };
                Ok(Expr::New {
                    class: Box::new(class),
                    args,
                    line,
                })
            }
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Static
                if matches!(self.peek_n_kind(1), TokenKind::Function | TokenKind::Fn) =>
            {
                self.advance();
                self.parse_closure_expr(true)
            }
            TokenKind::Function | TokenKind::Fn => self.parse_closure_expr(false),
            TokenKind::LBracket => self.parse_array_literal(TokenKind::RBracket),
            TokenKind::Array => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                self.parse_array_elements(TokenKind::RParen)
            }
            TokenKind::List => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                self.parse_list_destructure(TokenKind::RParen)
            }
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Ok(expr)
            }
            TokenKind::Ident(_) | TokenKind::Backslash | TokenKind::Static | TokenKind::Enum => {
                let qname = self.parse_qualified_name()?;
                Ok(Expr::Constant(qname))
            }
            _ => Err(self.error_here(&format!("unexpected token {:?}", self.peek_kind()))),
        }
    }

    fn parse_yield_expr(&mut self) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::Yield)?;
        let from =
            matches!(self.peek_kind(), TokenKind::Ident(s) if s.eq_ignore_ascii_case("from"));
        if from {
            self.advance();
        }
        if self.is_stmt_boundary() {
            return Ok(Expr::Yield {
                key: None,
                value: None,
                from,
            });
        }
        let first = self.parse_expr_bp(20)?;
        if !from && self.eat(&TokenKind::DoubleArrow) {
            let value = self.parse_expr_bp(20)?;
            Ok(Expr::Yield {
                key: Some(Box::new(first)),
                value: Some(Box::new(value)),
                from: false,
            })
        } else {
            Ok(Expr::Yield {
                key: None,
                value: Some(Box::new(first)),
                from,
            })
        }
    }

    fn parse_class_ref_expr(&mut self) -> Result<Expr, ParseError> {
        if self.eat(&TokenKind::LParen) {
            let expr = self.parse_expr()?;
            self.expect(&TokenKind::RParen)?;
            return Ok(expr);
        }
        if let TokenKind::Variable(v) = self.peek_kind().clone() {
            self.advance();
            let mut lhs = Expr::Variable(v);
            loop {
                match self.peek_kind() {
                    TokenKind::LBracket => {
                        self.advance();
                        let index = if matches!(self.peek_kind(), TokenKind::RBracket) {
                            None
                        } else {
                            Some(Box::new(self.parse_expr()?))
                        };
                        self.expect(&TokenKind::RBracket)?;
                        lhs = Expr::ArrayDimFetch {
                            target: Box::new(lhs),
                            index,
                        };
                    }
                    TokenKind::Arrow => {
                        self.advance();
                        let member = if let TokenKind::Variable(p) = self.peek_kind().clone() {
                            self.advance();
                            Expr::Variable(p)
                        } else {
                            let ident = self.parse_identifier_or_keyword()?;
                            Expr::String(ident.into())
                        };
                        lhs = Expr::PropertyFetch {
                            target: Box::new(lhs),
                            property: Box::new(member),
                            nullsafe: false,
                        };
                    }
                    _ => break,
                }
            }
            return Ok(lhs);
        }
        let qname = self.parse_qualified_name()?;
        Ok(Expr::Constant(qname))
    }

    fn parse_closure_expr(&mut self, is_static: bool) -> Result<Expr, ParseError> {
        if self.eat(&TokenKind::Fn) {
            let returns_reference = self.eat(&TokenKind::Ampersand);
            let params = self.parse_param_list()?;
            let return_type = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type_hint()?)
            } else {
                None
            };
            self.expect(&TokenKind::DoubleArrow)?;
            let body_expr = self.parse_expr()?;
            return Ok(Expr::Closure {
                returns_reference,
                is_static,
                params: Arc::new(params),
                uses: Vec::new(),
                return_type,
                body: Arc::new(vec![Stmt::Return(Some(body_expr))]),
                is_arrow: true,
            });
        }
        self.expect(&TokenKind::Function)?;
        let returns_reference = self.eat(&TokenKind::Ampersand);
        let params = self.parse_param_list()?;
        let mut uses = Vec::new();
        if self.eat(&TokenKind::Use) {
            self.expect(&TokenKind::LParen)?;
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                let by_ref = self.eat(&TokenKind::Ampersand);
                let name = self.expect_variable()?;
                uses.push(UseCapture { name, by_ref });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen)?;
        }
        let return_type = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type_hint()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(Expr::Closure {
            returns_reference,
            is_static,
            params: Arc::new(params),
            uses,
            return_type,
            body: Arc::new(body),
            is_arrow: false,
        })
    }

    fn parse_match_expr(&mut self) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::Match)?;
        self.expect(&TokenKind::LParen)?;
        let subject = self.parse_expr()?;
        self.expect(&TokenKind::RParen)?;
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            let conditions = if self.eat(&TokenKind::Default) {
                self.eat(&TokenKind::Comma);
                None
            } else {
                let mut conds = vec![self.parse_expr()?];
                while self.eat(&TokenKind::Comma) {
                    if matches!(self.peek_kind(), TokenKind::DoubleArrow) {
                        break;
                    }
                    conds.push(self.parse_expr()?);
                }
                Some(conds)
            };
            self.expect(&TokenKind::DoubleArrow)?;
            let body = self.parse_expr()?;
            arms.push(MatchArm { conditions, body });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(Expr::Match {
            subject: Box::new(subject),
            arms,
        })
    }

    fn parse_array_literal(&mut self, closing: TokenKind) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::LBracket)?;
        self.parse_array_elements(closing)
    }

    fn parse_array_elements(&mut self, closing: TokenKind) -> Result<Expr, ParseError> {
        let mut elements = Vec::new();
        while !self.is_eof() && self.peek_kind() != &closing {
            if matches!(self.peek_kind(), TokenKind::Comma) {
                // Sparse destructuring `[ , $b ] = $arr`
                self.advance();
                elements.push(ArrayElement {
                    omitted: true,
                    key: None,
                    value: Expr::Null,
                    unpack: false,
                    by_ref: false,
                });
                continue;
            }
            let unpack = self.eat(&TokenKind::Ellipsis);
            let mut by_ref = self.eat(&TokenKind::Ampersand);
            let first = self.parse_expr()?;
            if self.eat(&TokenKind::DoubleArrow) {
                by_ref = self.eat(&TokenKind::Ampersand);
                let value = self.parse_expr()?;
                elements.push(ArrayElement {
                    omitted: false,
                    key: Some(first),
                    value,
                    unpack: false,
                    by_ref,
                });
            } else {
                elements.push(ArrayElement {
                    omitted: false,
                    key: None,
                    value: first,
                    unpack,
                    by_ref,
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&closing)?;
        Ok(Expr::ArrayLiteral(elements))
    }

    fn parse_list_destructure(&mut self, closing: TokenKind) -> Result<Expr, ParseError> {
        let mut items = Vec::new();
        while !self.is_eof() && self.peek_kind() != &closing {
            if self.eat(&TokenKind::Comma) {
                items.push(None);
                continue;
            }
            let first = self.parse_expr()?;
            if self.eat(&TokenKind::DoubleArrow) {
                let target = self.parse_expr()?;
                items.push(Some((Some(first), target)));
            } else {
                items.push(Some((None, first)));
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&closing)?;
        Ok(Expr::ListDestructure(items))
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, ParseError> {
        self.expect(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
            let unpack = self.eat(&TokenKind::Ellipsis);
            // Check for PHP 8 named argument `ident: expr`
            let named = if !unpack && matches!(self.peek_n_kind(1), TokenKind::Colon) {
                match self.peek_kind() {
                    TokenKind::Ident(s) => {
                        let n = s.clone();
                        self.advance();
                        self.advance(); // consume `:`
                        Some(n)
                    }
                    _ if self.is_keyword_usable_as_ident() => {
                        let n = self.parse_identifier_or_keyword()?;
                        self.advance(); // consume `:`
                        Some(n)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let value = self.parse_expr()?;
            args.push(CallArg {
                name: named,
                value,
                unpack,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(args)
    }

    fn peek_assign_op(&self) -> Option<AssignOp> {
        match self.peek_kind() {
            TokenKind::Assign => Some(AssignOp::Assign),
            TokenKind::PlusAssign => Some(AssignOp::AddAssign),
            TokenKind::MinusAssign => Some(AssignOp::SubAssign),
            TokenKind::StarAssign => Some(AssignOp::MulAssign),
            TokenKind::SlashAssign => Some(AssignOp::DivAssign),
            TokenKind::PercentAssign => Some(AssignOp::ModAssign),
            TokenKind::PowAssign => Some(AssignOp::PowAssign),
            TokenKind::DotAssign => Some(AssignOp::ConcatAssign),
            TokenKind::BitwiseAndAssign => Some(AssignOp::BitwiseAndAssign),
            TokenKind::BitwiseOrAssign => Some(AssignOp::BitwiseOrAssign),
            TokenKind::BitwiseXorAssign => Some(AssignOp::BitwiseXorAssign),
            TokenKind::ShiftLeftAssign => Some(AssignOp::ShiftLeftAssign),
            TokenKind::ShiftRightAssign => Some(AssignOp::ShiftRightAssign),
            TokenKind::NullCoalesceAssign => Some(AssignOp::NullCoalesceAssign),
            _ => None,
        }
    }

    fn peek_binary_op(&self) -> Option<(BinaryOp, u8, u8)> {
        match self.peek_kind() {
            TokenKind::LogicalOr => Some((BinaryOp::LogicalOr, 10, 11)),
            TokenKind::LogicalXor => Some((BinaryOp::LogicalXor, 12, 13)),
            TokenKind::LogicalAnd => Some((BinaryOp::LogicalAnd, 14, 15)),
            TokenKind::NullCoalesce => Some((BinaryOp::NullCoalesce, 35, 34)), // right-assoc
            TokenKind::BooleanOr => Some((BinaryOp::BooleanOr, 40, 41)),
            TokenKind::BooleanAnd => Some((BinaryOp::BooleanAnd, 45, 46)),
            TokenKind::Pipe => Some((BinaryOp::BitwiseOr, 50, 51)),
            TokenKind::Caret => Some((BinaryOp::BitwiseXor, 55, 56)),
            TokenKind::Ampersand => Some((BinaryOp::BitwiseAnd, 60, 61)),
            TokenKind::Eq => Some((BinaryOp::Eq, 70, 71)),
            TokenKind::Identical => Some((BinaryOp::Identical, 70, 71)),
            TokenKind::NotEq => Some((BinaryOp::NotEq, 70, 71)),
            TokenKind::NotIdentical => Some((BinaryOp::NotIdentical, 70, 71)),
            TokenKind::Lt => Some((BinaryOp::Lt, 80, 81)),
            TokenKind::LtEq => Some((BinaryOp::LtEq, 80, 81)),
            TokenKind::Gt => Some((BinaryOp::Gt, 80, 81)),
            TokenKind::GtEq => Some((BinaryOp::GtEq, 80, 81)),
            TokenKind::Spaceship => Some((BinaryOp::Spaceship, 80, 81)),
            TokenKind::Instanceof => Some((BinaryOp::Instanceof, 160, 161)),
            TokenKind::ShiftLeft => Some((BinaryOp::ShiftLeft, 90, 91)),
            TokenKind::ShiftRight => Some((BinaryOp::ShiftRight, 90, 91)),
            TokenKind::Plus => Some((BinaryOp::Add, 100, 101)),
            TokenKind::Minus => Some((BinaryOp::Sub, 100, 101)),
            TokenKind::Dot => Some((BinaryOp::Concat, 88, 89)),
            TokenKind::Star => Some((BinaryOp::Mul, 110, 111)),
            TokenKind::Slash => Some((BinaryOp::Div, 110, 111)),
            TokenKind::Percent => Some((BinaryOp::Mod, 110, 111)),
            TokenKind::Pow => Some((BinaryOp::Pow, 180, 179)), // right-assoc
            _ => None,
        }
    }

    // --- Token Helpers ---

    fn parse_qualified_name(&mut self) -> Result<String, ParseError> {
        let mut out = String::new();
        if self.eat(&TokenKind::Backslash) {
            out.push('\\');
        }
        let first = self.parse_identifier_or_keyword()?;
        out.push_str(&first);
        while matches!(self.peek_kind(), TokenKind::Backslash)
            && !matches!(self.peek_n_kind(1), TokenKind::LBrace)
        {
            self.advance();
            out.push('\\');
            let seg = self.parse_identifier_or_keyword()?;
            out.push_str(&seg);
        }
        Ok(out)
    }

    fn parse_identifier_or_keyword(&mut self) -> Result<String, ParseError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(s) => {
                self.advance();
                Ok(s)
            }
            _ => {
                if let Some(kw) = token_kind_as_ident_str(&tok.kind) {
                    self.advance();
                    Ok(tok.spelling.unwrap_or_else(|| kw.to_string()))
                } else {
                    Err(self.error_here(&format!("expected identifier, found {:?}", tok.kind)))
                }
            }
        }
    }

    fn is_keyword_usable_as_ident(&self) -> bool {
        token_kind_as_ident_str(self.peek_kind()).is_some()
    }

    fn expect_variable(&mut self) -> Result<String, ParseError> {
        if let TokenKind::Variable(v) = self.peek_kind().clone() {
            self.advance();
            Ok(v)
        } else {
            Err(self.error_here(&format!("expected variable, found {:?}", self.peek_kind())))
        }
    }

    fn is_stmt_boundary(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Semicolon | TokenKind::CloseTag | TokenKind::Eof
        )
    }

    fn expect_stmt_end(&mut self) -> Result<(), ParseError> {
        if self.eat(&TokenKind::Semicolon) {
            return Ok(());
        }
        if matches!(
            self.peek_kind(),
            TokenKind::CloseTag | TokenKind::Eof | TokenKind::RBrace
        ) {
            self.eat(&TokenKind::CloseTag);
            return Ok(());
        }
        Err(self.error_here(&format!(
            "expected ';' or '?>', found {:?}",
            self.peek_kind()
        )))
    }

    fn expect(&mut self, expected: &TokenKind) -> Result<Token, ParseError> {
        if self.peek_kind() == expected {
            Ok(self.advance())
        } else {
            Err(self.error_here(&format!(
                "expected {:?}, found {:?}",
                expected,
                self.peek_kind()
            )))
        }
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.peek_kind() == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("tokens must end with Eof"))
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn eat_first_class_call(&mut self) -> bool {
        if matches!(self.peek_kind(), TokenKind::LParen)
            && matches!(self.peek_n_kind(1), TokenKind::Ellipsis)
            && matches!(self.peek_n_kind(2), TokenKind::RParen)
        {
            self.advance();
            self.advance();
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek_n_kind(&self, offset: usize) -> &TokenKind {
        &self
            .tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("tokens must end with Eof"))
            .kind
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn error_here(&self, msg: &str) -> ParseError {
        ParseError::SyntaxError {
            message: msg.to_string(),
            line: self.peek().line,
        }
    }
}

fn is_lvalue_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Variable(_)
            | Expr::VariableVariable(_)
            | Expr::ArrayDimFetch { .. }
            | Expr::PropertyFetch { .. }
            | Expr::StaticProperty { .. }
            | Expr::ListDestructure(_)
            | Expr::ArrayLiteral(_)
    )
}

/// PHP parses `!$a = $b` and `@$a = $b` as unary wrapping the assignment.
fn is_php_assignable(expr: &Expr) -> bool {
    if is_lvalue_expr(expr) {
        return true;
    }
    match expr {
        Expr::Unary {
            op: UnaryOp::Not | UnaryOp::Silence,
            expr,
        } => is_php_assignable(expr),
        _ => false,
    }
}

fn nest_assign(lhs: Expr, op: AssignOp, rhs: Expr) -> Expr {
    match lhs {
        Expr::Unary {
            op: uop @ (UnaryOp::Not | UnaryOp::Silence),
            expr,
        } if is_php_assignable(&expr) => Expr::Unary {
            op: uop,
            expr: Box::new(nest_assign(*expr, op, rhs)),
        },
        target => Expr::Assign {
            op,
            target: Box::new(target),
            value: Box::new(rhs),
        },
    }
}

fn token_kind_as_ident_str(kind: &TokenKind) -> Option<&'static str> {
    match kind {
        TokenKind::Class => Some("class"),
        TokenKind::Enum => Some("enum"),
        TokenKind::Eval => Some("eval"),
        TokenKind::Goto => Some("goto"),
        TokenKind::Yield => Some("yield"),
        TokenKind::Default => Some("default"),
        TokenKind::Match => Some("match"),
        TokenKind::Fn => Some("fn"),
        TokenKind::Static => Some("static"),
        TokenKind::Public => Some("public"),
        TokenKind::Protected => Some("protected"),
        TokenKind::Private => Some("private"),
        TokenKind::Readonly => Some("readonly"),
        TokenKind::Return => Some("return"),
        TokenKind::New => Some("new"),
        TokenKind::Clone => Some("clone"),
        TokenKind::List => Some("list"),
        TokenKind::Array => Some("array"),
        TokenKind::Isset => Some("isset"),
        TokenKind::Empty => Some("empty"),
        TokenKind::Unset => Some("unset"),
        TokenKind::Exit => Some("exit"),
        TokenKind::Print => Some("print"),
        TokenKind::Echo => Some("echo"),
        TokenKind::Include => Some("include"),
        TokenKind::IncludeOnce => Some("include_once"),
        TokenKind::Require => Some("require"),
        TokenKind::RequireOnce => Some("require_once"),
        TokenKind::Global => Some("global"),
        TokenKind::Use => Some("use"),
        TokenKind::Namespace => Some("namespace"),
        TokenKind::Trait => Some("trait"),
        TokenKind::Interface => Some("interface"),
        TokenKind::Extends => Some("extends"),
        TokenKind::Implements => Some("implements"),
        TokenKind::Final => Some("final"),
        TokenKind::Abstract => Some("abstract"),
        TokenKind::Const => Some("const"),
        TokenKind::Function => Some("function"),
        TokenKind::Try => Some("try"),
        TokenKind::Catch => Some("catch"),
        TokenKind::Finally => Some("finally"),
        TokenKind::Throw => Some("throw"),
        TokenKind::If => Some("if"),
        TokenKind::Elseif => Some("elseif"),
        TokenKind::Else => Some("else"),
        TokenKind::While => Some("while"),
        TokenKind::Do => Some("do"),
        TokenKind::For => Some("for"),
        TokenKind::Foreach => Some("foreach"),
        TokenKind::Switch => Some("switch"),
        TokenKind::Case => Some("case"),
        TokenKind::Break => Some("break"),
        TokenKind::Continue => Some("continue"),
        TokenKind::True => Some("true"),
        TokenKind::False => Some("false"),
        TokenKind::Null => Some("null"),
        TokenKind::Instanceof => Some("instanceof"),
        TokenKind::As => Some("as"),
        TokenKind::Declare => Some("declare"),
        TokenKind::Endif => Some("endif"),
        TokenKind::Endwhile => Some("endwhile"),
        TokenKind::Endfor => Some("endfor"),
        TokenKind::Endforeach => Some("endforeach"),
        TokenKind::Endswitch => Some("endswitch"),
        TokenKind::LogicalAnd => Some("and"),
        TokenKind::LogicalOr => Some("or"),
        TokenKind::LogicalXor => Some("xor"),
        _ => None,
    }
}
