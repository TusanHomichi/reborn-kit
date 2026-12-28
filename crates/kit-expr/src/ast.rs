//! Abstract syntax tree for `kit-expr`.

use kit_diag::Span;

/// Unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// Checked integer negation (`-x`).
    Neg,
    /// Logical negation (`!b`).
    Not,
    /// Bitwise NOT (`~x`).
    BitNot,
}

/// Binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    /// Short-circuit logical OR (`||`).
    Or,
    /// Short-circuit logical AND (`&&`).
    And,
    /// Equality (`==`).
    Eq,
    /// Inequality (`!=`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
    /// Bitwise OR (`|`).
    BitOr,
    /// Bitwise XOR (`^`).
    BitXor,
    /// Bitwise AND (`&`).
    BitAnd,
    /// Left shift (`<<`).
    Shl,
    /// Arithmetic right shift (`>>`).
    Shr,
    /// Checked addition (`+`).
    Add,
    /// Checked subtraction (`-`).
    Sub,
    /// Checked multiplication (`*`).
    Mul,
    /// Checked division (`/`).
    Div,
    /// Checked remainder (`%`).
    Rem,
}

/// A spanned expression node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    /// Byte span in source.
    pub span: Span,
    /// Height of this AST subtree (leaf = 1).
    pub(crate) height: usize,
    /// Node payload.
    pub kind: ExprKind,
}

/// Expression node kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    /// Integer literal.
    Int(i64),
    /// Boolean literal.
    Bool(bool),
    /// String literal.
    Str(String),
    /// Variable reference (input parameter or local `let` binding).
    Var(String),
    /// Unary operation.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand.
        expr: Box<Expr>,
    },
    /// Binary operation.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// Conditional expression (`if cond { then_expr } else { else_expr }`).
    If {
        /// Condition expression (must be `Bool`).
        cond: Box<Expr>,
        /// Branch evaluated when `cond` is `true`.
        then_branch: Box<Expr>,
        /// Branch evaluated when `cond` is `false`.
        else_branch: Box<Expr>,
    },
    /// Local immutable binding (`let name = value; body`).
    Let {
        /// Binding name.
        name: String,
        /// Initializer expression.
        value: Box<Expr>,
        /// Continuation expression in which `name` is in scope.
        body: Box<Expr>,
    },
    /// Function call (built-in intrinsic or host-registered function).
    Call {
        /// Function identifier.
        name: String,
        /// Positional argument expressions.
        args: Vec<Expr>,
    },
}
