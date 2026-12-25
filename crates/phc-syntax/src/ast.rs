#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Span {
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub file_path: Option<PathBuf>,
    pub strict_types: bool,
    pub statements: Vec<Stmt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<CallArg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub type_hint: Option<String>,
    pub by_ref: bool,
    pub variadic: bool,
    pub default: Option<Expr>,
    pub promoted_visibility: Option<Visibility>,
    pub readonly: bool,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseCapture {
    pub name: String,
    pub by_ref: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyDecl {
    pub name: String,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_readonly: bool,
    pub type_hint: Option<String>,
    pub default: Option<Expr>,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassConstDecl {
    #[serde(default)]
    pub is_final: bool,
    #[serde(default)]
    pub type_hint: Option<String>,
    pub name: String,
    pub visibility: Visibility,
    pub value: Expr,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumCaseDecl {
    pub name: String,
    pub value: Option<Expr>,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitUse {
    pub traits: Vec<String>,
    pub adaptations: Vec<TraitAdaptation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraitAdaptation {
    Alias {
        trait_name: Option<String>,
        method: String,
        alias: Option<String>,
        visibility: Option<Visibility>,
    },
    InsteadOf {
        trait_name: String,
        method: String,
        instead_of: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodDecl {
    #[serde(default)]
    pub returns_reference: bool,
    pub name: String,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_abstract: bool,
    #[serde(default)]
    pub is_final: bool,
    pub params: Arc<Vec<Param>>,
    pub return_type: Option<String>,
    pub body: Option<Arc<Vec<Stmt>>>,
    pub line: u32,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchClause {
    pub types: Vec<String>,
    pub var: Option<String>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchCase {
    pub condition: Option<Expr>, // None = default
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchArm {
    pub conditions: Option<Vec<Expr>>, // None = default
    pub body: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IncludeKind {
    Require,
    RequireOnce,
    Include,
    IncludeOnce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportKind {
    Class,
    Function,
    Constant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stmt {
    InlineHtml(phc_value::PhpString),
    Echo(Vec<Expr>),
    Expr {
        expr: Expr,
        line: u32,
    },
    Block(Vec<Stmt>),
    Declare {
        strict_types: bool,
        body: Option<Vec<Stmt>>,
    },
    Namespace {
        name: Option<String>,
        body: Option<Vec<Stmt>>,
    },
    Use {
        imports: Vec<(ImportKind, String, String)>, // (kind, full_name, alias)
    },
    ConstDecl {
        constants: Vec<(String, Expr)>,
    },
    Global {
        vars: Vec<String>,
    },
    StaticVar {
        vars: Vec<(String, Option<Expr>)>,
    },
    Unset {
        targets: Vec<Expr>,
    },
    If {
        condition: Expr,
        then_branch: Vec<Stmt>,
        elseif_branches: Vec<(Expr, Vec<Stmt>)>,
        else_branch: Option<Vec<Stmt>>,
    },
    While {
        condition: Expr,
        body: Vec<Stmt>,
    },
    DoWhile {
        body: Vec<Stmt>,
        condition: Expr,
    },
    For {
        init: Vec<Expr>,
        condition: Vec<Expr>,
        update: Vec<Expr>,
        body: Vec<Stmt>,
    },
    Foreach {
        iterable: Expr,
        key_var: Option<Expr>,
        value_var: Expr,
        by_ref: bool,
        body: Vec<Stmt>,
    },
    Switch {
        expr: Expr,
        cases: Vec<SwitchCase>,
    },
    Try {
        body: Vec<Stmt>,
        catches: Vec<CatchClause>,
        finally_body: Option<Vec<Stmt>>,
    },
    Return(Option<Expr>),
    Break(Option<Expr>),
    Continue(Option<Expr>),
    Goto {
        label: String,
        line: u32,
    },
    Label {
        name: String,
        line: u32,
    },
    Throw(Expr),
    FunctionDecl {
        #[serde(default)]
        returns_reference: bool,
        name: String,
        params: Arc<Vec<Param>>,
        return_type: Option<String>,
        body: Arc<Vec<Stmt>>,
        line: u32,
        #[serde(default)]
        attributes: Vec<Attribute>,
    },
    ClassDecl {
        name: String,
        is_abstract: bool,
        is_final: bool,
        is_interface: bool,
        is_trait: bool,
        is_enum: bool,
        enum_backing: Option<String>,
        extends: Option<String>,
        implements: Vec<String>,
        used_traits: Vec<TraitUse>,
        constants: Vec<ClassConstDecl>,
        properties: Vec<PropertyDecl>,
        methods: Vec<MethodDecl>,
        enum_cases: Vec<EnumCaseDecl>,
        line: u32,
        #[serde(default)]
        attributes: Vec<Attribute>,
    },
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallArg {
    pub name: Option<String>,
    pub value: Expr,
    pub unpack: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrayElement {
    /// An empty position in a short destructuring pattern, distinct from literal null.
    #[serde(default)]
    pub omitted: bool,
    pub key: Option<Expr>,
    pub value: Expr,
    pub unpack: bool,
    pub by_ref: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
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
    LogicalAnd,
    LogicalOr,
    LogicalXor,
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    ShiftLeft,
    ShiftRight,
    NullCoalesce,
    Instanceof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssignOp {
    Assign,
    AssignRef,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    ConcatAssign,
    BitwiseAndAssign,
    BitwiseOrAssign,
    BitwiseXorAssign,
    ShiftLeftAssign,
    ShiftRightAssign,
    NullCoalesceAssign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Plus,
    Neg,
    Not,
    BitwiseNot,
    Silence,
    PreInc,
    PreDec,
    PostInc,
    PostDec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastKind {
    Int,
    Float,
    String,
    Bool,
    Array,
    Object,
    Unset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MagicConst {
    Dir,
    File,
    Line(u32),
    Class,
    Method,
    Function,
    Namespace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    Null,
    Bool(bool),
    Int(i64),
    /// Stored as string bits or exact float string for Eq derive
    Float(Arc<str>),
    String(phc_value::PhpString),
    InterpolatedString(Vec<Expr>),
    MagicConst(MagicConst),
    Constant(String),
    ClassConstant {
        class: Box<Expr>,
        name: String,
    },
    DynamicClassConstant {
        class: Box<Expr>,
        name: Box<Expr>,
    },
    Variable(String),
    VariableVariable(Box<Expr>),
    StaticProperty {
        class: Box<Expr>,
        property: String,
    },
    PropertyFetch {
        target: Box<Expr>,
        property: Box<Expr>,
        nullsafe: bool,
    },
    ArrayDimFetch {
        target: Box<Expr>,
        index: Option<Box<Expr>>,
    },
    ArrayLiteral(Vec<ArrayElement>),
    ListDestructure(Vec<Option<(Option<Expr>, Expr)>>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Cast {
        kind: CastKind,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Ternary {
        condition: Box<Expr>,
        then_expr: Option<Box<Expr>>, // None for shorthand `$a ?: $b`
        else_expr: Box<Expr>,
    },
    Match {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    FunctionCall {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        line: u32,
    },
    MethodCall {
        target: Box<Expr>,
        method: Box<Expr>,
        args: Vec<CallArg>,
        nullsafe: bool,
        line: u32,
    },
    StaticCall {
        class: Box<Expr>,
        method: Box<Expr>,
        args: Vec<CallArg>,
        line: u32,
    },
    New {
        class: Box<Expr>,
        args: Vec<CallArg>,
        line: u32,
    },
    AnonymousClass {
        decl: Box<Stmt>,
        args: Vec<CallArg>,
        line: u32,
    },
    /// PHP 8.1 first-class callable: `strlen(...)`, `$obj->m(...)`, `Foo::bar(...)`.
    FirstClassCallable {
        target: Box<Expr>,
        line: u32,
    },
    Yield {
        key: Option<Box<Expr>>,
        value: Option<Box<Expr>>,
        from: bool,
    },
    Clone(Box<Expr>),
    Closure {
        #[serde(default)]
        returns_reference: bool,
        is_static: bool,
        params: Arc<Vec<Param>>,
        uses: Vec<UseCapture>,
        return_type: Option<String>,
        body: Arc<Vec<Stmt>>,
        is_arrow: bool,
    },
    Isset(Vec<Expr>),
    Empty(Box<Expr>),
    Print(Box<Expr>),
    Exit(Option<Box<Expr>>),
    Eval(Box<Expr>),
    Include {
        kind: IncludeKind,
        path: Box<Expr>,
        line: u32,
    },
    Throw(Box<Expr>),
}
