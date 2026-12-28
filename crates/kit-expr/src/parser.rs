//! Recursive-descent parser for `kit-expr` with bounded AST depth and node count.

use crate::ast::{BinaryOp, Expr, ExprKind, UnaryOp};
use crate::compiler::CompileLimits;
use crate::error::{CompileError, CompileErrorKind};
use crate::lexer::{I64_MIN_MAG, TokKind, Token, lex};
use kit_diag::Span;

pub(crate) fn parse_expr(src: &str, limits: &CompileLimits) -> Result<Expr, CompileError> {
    if src.len() > limits.max_source_bytes {
        return Err(CompileError::new(
            Span {
                start: 0,
                end: src.len(),
            },
            CompileErrorKind::LimitExceeded {
                limit: "source byte length",
                found: src.len(),
                max: limits.max_source_bytes,
            },
        ));
    }
    let tokens = lex(src)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        nodes: 0,
        depth: 0,
        limits,
    };
    let expr = parser.parse_sequence()?;
    if parser.peek().kind != TokKind::Eof {
        return Err(CompileError::new(
            parser.peek().span,
            CompileErrorKind::Syntax("unexpected trailing token".to_owned()),
        ));
    }
    Ok(expr)
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    nodes: usize,
    depth: usize,
    limits: &'a CompileLimits,
}

impl Parser<'_> {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn advance(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn bump_node(&mut self, span: Span, kind: ExprKind) -> Result<Expr, CompileError> {
        self.nodes += 1;
        if self.nodes > self.limits.max_ast_nodes {
            return Err(CompileError::new(
                span,
                CompileErrorKind::LimitExceeded {
                    limit: "AST node count",
                    found: self.nodes,
                    max: self.limits.max_ast_nodes,
                },
            ));
        }
        let height = match &kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Var(_) => 1,
            ExprKind::Unary { expr, .. } => 1 + expr.height,
            ExprKind::Binary { lhs, rhs, .. } => 1 + lhs.height.max(rhs.height),
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => 1 + cond.height.max(then_branch.height).max(else_branch.height),
            ExprKind::Let { value, body, .. } => 1 + value.height.max(body.height),
            ExprKind::Call { args, .. } => 1 + args.iter().map(|a| a.height).max().unwrap_or(0),
        };
        if height > self.limits.max_ast_depth {
            return Err(CompileError::new(
                span,
                CompileErrorKind::LimitExceeded {
                    limit: "AST nesting depth",
                    found: height,
                    max: self.limits.max_ast_depth,
                },
            ));
        }
        Ok(Expr { span, height, kind })
    }

    fn enter_depth(&mut self, span: Span) -> Result<(), CompileError> {
        self.depth += 1;
        if self.depth > self.limits.max_ast_depth {
            return Err(CompileError::new(
                span,
                CompileErrorKind::LimitExceeded {
                    limit: "AST nesting depth",
                    found: self.depth,
                    max: self.limits.max_ast_depth,
                },
            ));
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth -= 1;
    }

    fn expect(&mut self, expected: &TokKind, desc: &str) -> Result<Token, CompileError> {
        if &self.peek().kind == expected {
            Ok(self.advance())
        } else {
            Err(CompileError::new(
                self.peek().span,
                CompileErrorKind::Syntax(format!("expected {desc}")),
            ))
        }
    }

    /// Parses zero or more `let name = expr;` statements followed by a final
    /// value expression.
    fn parse_sequence(&mut self) -> Result<Expr, CompileError> {
        let span = self.peek().span;
        self.enter_depth(span)?;
        let res = self.parse_sequence_inner();
        self.leave_depth();
        res
    }

    fn parse_sequence_inner(&mut self) -> Result<Expr, CompileError> {
        if self.peek().kind == TokKind::Let {
            let let_tok = self.advance();
            let name_tok = self.advance();
            let TokKind::Ident(name) = name_tok.kind else {
                return Err(CompileError::new(
                    name_tok.span,
                    CompileErrorKind::Syntax("expected identifier after `let`".to_owned()),
                ));
            };
            self.expect(&TokKind::Eq, "`=` after `let` binding name")?;
            let value = self.parse_or()?;
            self.expect(&TokKind::Semi, "`;` after `let` binding value")?;
            let body = self.parse_sequence()?;
            let full_span = Span {
                start: let_tok.span.start,
                end: body.span.end,
            };
            self.bump_node(
                full_span,
                ExprKind::Let {
                    name,
                    value: Box::new(value),
                    body: Box::new(body),
                },
            )
        } else {
            self.parse_or()
        }
    }

    fn parse_or(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_and()?;
        while self.peek().kind == TokKind::OrOr {
            self.advance();
            let rhs = self.parse_and()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op: BinaryOp::Or,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_cmp()?;
        while self.peek().kind == TokKind::AndAnd {
            self.advance();
            let rhs = self.parse_cmp()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op: BinaryOp::And,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, CompileError> {
        let lhs = self.parse_bitor()?;
        let op = match self.peek().kind {
            TokKind::EqEq => BinaryOp::Eq,
            TokKind::NotEq => BinaryOp::Ne,
            TokKind::Lt => BinaryOp::Lt,
            TokKind::Le => BinaryOp::Le,
            TokKind::Gt => BinaryOp::Gt,
            TokKind::Ge => BinaryOp::Ge,
            _ => return Ok(lhs),
        };
        self.advance();
        let rhs = self.parse_bitor()?;
        let span = Span {
            start: lhs.span.start,
            end: rhs.span.end,
        };
        self.bump_node(
            span,
            ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        )
    }

    fn parse_bitor(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_bitxor()?;
        while self.peek().kind == TokKind::Pipe {
            self.advance();
            let rhs = self.parse_bitxor()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op: BinaryOp::BitOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_bitand()?;
        while self.peek().kind == TokKind::Caret {
            self.advance();
            let rhs = self.parse_bitand()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op: BinaryOp::BitXor,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_shift()?;
        while self.peek().kind == TokKind::Amp {
            self.advance();
            let rhs = self.parse_shift()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op: BinaryOp::BitAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Shl => BinaryOp::Shl,
                TokKind::Shr => BinaryOp::Shr,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_add()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Plus => BinaryOp::Add,
                TokKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_mul()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Star => BinaryOp::Mul,
                TokKind::Slash => BinaryOp::Div,
                TokKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_unary()?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            lhs = self.bump_node(
                span,
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            )?;
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, CompileError> {
        let op = match self.peek().kind {
            TokKind::Minus => Some(UnaryOp::Neg),
            TokKind::Bang => Some(UnaryOp::Not),
            TokKind::Tilde => Some(UnaryOp::BitNot),
            _ => None,
        };
        if let Some(op) = op {
            let tok = self.advance();
            if op == UnaryOp::Neg
                && let TokKind::Int(I64_MIN_MAG) = self.peek().kind
            {
                let lit = self.advance();
                let span = Span {
                    start: tok.span.start,
                    end: lit.span.end,
                };
                return self.bump_node(span, ExprKind::Int(i64::MIN));
            }
            self.enter_depth(tok.span)?;
            let operand = self.parse_unary();
            self.leave_depth();
            let operand = operand?;
            let span = Span {
                start: tok.span.start,
                end: operand.span.end,
            };
            return self.bump_node(
                span,
                ExprKind::Unary {
                    op,
                    expr: Box::new(operand),
                },
            );
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, CompileError> {
        let tok = self.advance();
        match tok.kind {
            TokKind::Int(mag) => {
                let v = i64::try_from(mag).map_err(|_| {
                    CompileError::new(
                        tok.span,
                        CompileErrorKind::Lex("integer literal overflows i64".to_owned()),
                    )
                })?;
                self.bump_node(tok.span, ExprKind::Int(v))
            }
            TokKind::True => self.bump_node(tok.span, ExprKind::Bool(true)),
            TokKind::False => self.bump_node(tok.span, ExprKind::Bool(false)),
            TokKind::Str(s) => {
                if s.len() > self.limits.max_string_bytes {
                    return Err(CompileError::new(
                        tok.span,
                        CompileErrorKind::LimitExceeded {
                            limit: "string literal byte length",
                            found: s.len(),
                            max: self.limits.max_string_bytes,
                        },
                    ));
                }
                self.bump_node(tok.span, ExprKind::Str(s))
            }
            TokKind::LParen => {
                self.enter_depth(tok.span)?;
                let inner = self.parse_sequence();
                self.leave_depth();
                let inner = inner?;
                let close = self.expect(&TokKind::RParen, "`)`")?;
                Ok(Expr {
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                    height: inner.height,
                    kind: inner.kind,
                })
            }
            TokKind::LBrace => {
                self.enter_depth(tok.span)?;
                let inner = self.parse_sequence();
                self.leave_depth();
                let inner = inner?;
                let close = self.expect(&TokKind::RBrace, "`}`")?;
                Ok(Expr {
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                    height: inner.height,
                    kind: inner.kind,
                })
            }
            TokKind::If => {
                self.enter_depth(tok.span)?;
                let res = self.parse_if(tok.span);
                self.leave_depth();
                res
            }
            TokKind::Ident(name) => {
                if self.peek().kind == TokKind::LParen {
                    self.advance();
                    self.enter_depth(tok.span)?;
                    let res = self.parse_call_args(tok.span, name);
                    self.leave_depth();
                    res
                } else {
                    self.bump_node(tok.span, ExprKind::Var(name))
                }
            }
            _ => Err(CompileError::new(
                tok.span,
                CompileErrorKind::Syntax("expected expression".to_owned()),
            )),
        }
    }

    fn parse_if(&mut self, if_span: Span) -> Result<Expr, CompileError> {
        let cond = self.parse_or()?;
        self.expect(&TokKind::LBrace, "`{` after `if` condition")?;
        let then_branch = self.parse_sequence()?;
        self.expect(&TokKind::RBrace, "`}` after `if` branch")?;
        self.expect(&TokKind::Else, "`else` after `if` branch")?;
        let else_branch = if self.peek().kind == TokKind::If {
            let nested_if = self.advance();
            self.enter_depth(nested_if.span)?;
            let res = self.parse_if(nested_if.span);
            self.leave_depth();
            res?
        } else {
            self.expect(&TokKind::LBrace, "`{` after `else`")?;
            let expr = self.parse_sequence()?;
            self.expect(&TokKind::RBrace, "`}` after `else` branch")?;
            expr
        };
        let span = Span {
            start: if_span.start,
            end: else_branch.span.end,
        };
        self.bump_node(
            span,
            ExprKind::If {
                cond: Box::new(cond),
                then_branch: Box::new(then_branch),
                else_branch: Box::new(else_branch),
            },
        )
    }

    fn parse_call_args(&mut self, name_span: Span, name: String) -> Result<Expr, CompileError> {
        let mut args = Vec::new();
        if self.peek().kind != TokKind::RParen {
            loop {
                args.push(self.parse_or()?);
                if self.peek().kind == TokKind::Comma {
                    self.advance();
                    if self.peek().kind == TokKind::RParen {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        let close = self.expect(&TokKind::RParen, "`)` after call arguments")?;
        self.bump_node(
            Span {
                start: name_span.start,
                end: close.span.end,
            },
            ExprKind::Call { name, args },
        )
    }
}
