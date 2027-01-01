//! Engine-independent data types, resolved expressions, and relation operators.

use std::{borrow::Cow, collections::BTreeMap, fmt, sync::Arc};

pub type Schema = Vec<Field>;
pub type Catalog = BTreeMap<String, Schema>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: Type,
}

impl Field {
    pub fn new(name: impl Into<String>, ty: Type) -> Self {
        Self {
            name: name.into(),
            ty,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Type {
    pub kind: Kind,
    pub nullable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Null,
    Boolean,
    Integer,
    WideInteger,
    Decimal,
    Float,
    String,
    Date,
    Timestamp(TimestampPrecision),
    TimestampTz,
    Object(Schema),
    List(Box<Type>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimestampPrecision {
    Seconds,
    Milliseconds,
    Microseconds,
    Nanoseconds,
}

impl Type {
    pub fn new(kind: Kind, nullable: bool) -> Self {
        Self { kind, nullable }
    }

    pub fn optional(mut self) -> Self {
        self.nullable = true;
        self
    }

    pub fn object(fields: Schema, nullable: bool) -> Self {
        Self::new(Kind::Object(fields), nullable)
    }

    pub fn list(element: Type, nullable: bool) -> Self {
        Self::new(Kind::List(Box::new(element)), nullable)
    }

    pub fn numeric(&self) -> bool {
        matches!(
            self.kind,
            Kind::Integer | Kind::WideInteger | Kind::Decimal | Kind::Float
        )
    }

    pub fn sum_result(&self) -> Self {
        let kind = if self.kind == Kind::Integer {
            Kind::WideInteger
        } else {
            self.kind.clone()
        };
        Self::new(kind, true)
    }

    pub fn ordered_scalar(&self) -> bool {
        self.numeric()
            || matches!(
                self.kind,
                Kind::String | Kind::Date | Kind::Timestamp(_) | Kind::TimestampTz
            )
    }
}

fn comma<T>(
    f: &mut fmt::Formatter<'_>,
    items: &[T],
    mut print: impl FnMut(&mut fmt::Formatter<'_>, &T) -> fmt::Result,
) -> fmt::Result {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            write!(f, ", ")?;
        }
        print(f, item)?;
    }
    Ok(())
}

pub fn display_name(name: &str) -> Cow<'_, str> {
    let mut chars = name.chars();
    if chars
        .next()
        .is_some_and(|ch| ch.is_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
        && !matches!(name, "null" | "true" | "false" | "not")
    {
        Cow::Borrowed(name)
    } else if name.chars().any(char::is_control) {
        Cow::Owned(format!("{name:?}"))
    } else {
        Cow::Owned(format!(
            "`{}`",
            name.replace('\\', "\\\\").replace('`', "\\`")
        ))
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Null => return write!(f, "Null"),
            Kind::Boolean => write!(f, "Boolean")?,
            Kind::Integer => write!(f, "Integer")?,
            Kind::WideInteger => write!(f, "WideInteger")?,
            Kind::Decimal => write!(f, "Decimal")?,
            Kind::Float => write!(f, "Float")?,
            Kind::String => write!(f, "String")?,
            Kind::Date => write!(f, "Date")?,
            Kind::Timestamp(unit) => write!(
                f,
                "{}",
                match unit {
                    TimestampPrecision::Seconds => "Timestamp(s)",
                    TimestampPrecision::Milliseconds => "Timestamp(ms)",
                    TimestampPrecision::Microseconds => "Timestamp",
                    TimestampPrecision::Nanoseconds => "Timestamp(ns)",
                }
            )?,
            Kind::TimestampTz => write!(f, "TimestampTZ")?,
            Kind::Object(fields) => {
                write!(f, "{{")?;
                comma(f, fields, |f, field| {
                    if f.alternate() {
                        write!(f, "{}: {:#}", display_name(&field.name), field.ty)
                    } else {
                        write!(f, "{}: {}", field.name, field.ty)
                    }
                })?;
                write!(f, "}}")?;
            }
            Kind::List(element) if f.alternate() => write!(f, "List<{element:#}>")?,
            Kind::List(element) => write!(f, "List<{element}>")?,
        }
        if self.nullable && !f.alternate() {
            write!(f, "?")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Binding(pub u32);

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Literal {
    Null,
    Boolean(bool),
    Integer(i64),
    Decimal(String),
    /// A number written beside a Float operand, in its original spelling.
    Float(String),
    String(String),
}

impl Literal {
    pub fn ty(&self) -> Type {
        match self {
            Self::Null => Type::new(Kind::Null, true),
            Self::Boolean(_) => Type::new(Kind::Boolean, false),
            Self::Integer(_) => Type::new(Kind::Integer, false),
            Self::Decimal(_) => Type::new(Kind::Decimal, false),
            Self::Float(_) => Type::new(Kind::Float, false),
            Self::String(_) => Type::new(Kind::String, false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unary {
    Plus,
    Minus,
    Not,
    IsNull,
    IsNotNull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Quotient,
    Remainder,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expr {
    pub ty: Type,
    pub node: Expression,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expression {
    Literal(Literal),
    Ref(Binding),
    Field(Box<Expr>, String),
    Index(Box<Expr>, u64),
    Collect(Box<Plan>),
    Unary(Unary, Box<Expr>),
    Binary(Binary, Box<Expr>, Box<Expr>),
    Object(Vec<NamedExpr>),
    List(Vec<Expr>),
    Map {
        input: Box<Expr>,
        item: Binding,
        body: Box<Expr>,
    },
    Construct {
        input: Box<Expr>,
        item: Binding,
        body: Box<Expr>,
    },
    Flatten(Box<Expr>),
    Length(Box<Expr>),
    Year(Box<Expr>),
    Convert(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedExpr {
    pub name: String,
    pub expr: Expr,
}

impl NamedExpr {
    pub fn new(name: impl Into<String>, expr: Expr) -> Self {
        Self {
            name: name.into(),
            expr,
        }
    }
}

impl Expr {
    pub fn new(ty: Type, node: Expression) -> Self {
        Self { ty, node }
    }

    pub fn reference(binding: Binding, ty: Type) -> Self {
        Self::new(ty, Expression::Ref(binding))
    }

    pub fn field(receiver: Self, field: &Field) -> Self {
        let mut ty = field.ty.clone();
        ty.nullable |= receiver.ty.nullable;
        Self::new(
            ty,
            Expression::Field(Box::new(receiver), field.name.clone()),
        )
    }

    pub fn literal(value: Literal) -> Self {
        Self::new(value.ty(), Expression::Literal(value))
    }

    pub fn object(fields: Vec<NamedExpr>) -> Self {
        Self::new(
            Type::object(schema(&fields), false),
            Expression::Object(fields),
        )
    }

    pub fn map(input: Self, item: Binding, body: Self) -> Self {
        let mut element = body.ty.clone();
        if let Kind::List(input_element) = &input.ty.kind {
            element.nullable |= input_element.nullable;
        }
        let ty = Type::list(element, input.ty.nullable);
        Self::new(
            ty,
            Expression::Map {
                input: Box::new(input),
                item,
                body: Box::new(body),
            },
        )
    }

    pub fn construct(input: Self, item: Binding, body: Self) -> Self {
        let mut ty = body.ty.clone();
        ty.nullable |= input.ty.nullable;
        Self::new(
            ty,
            Expression::Construct {
                input: Box::new(input),
                item,
                body: Box::new(body),
            },
        )
    }
}

pub fn schema(fields: &[NamedExpr]) -> Schema {
    fields
        .iter()
        .map(|field| Field::new(&field.name, field.expr.ty.clone()))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub schema: Schema,
    pub node: Relation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relation {
    Scan(String),
    Named {
        name: String,
        input: Arc<Plan>,
    },
    Filter {
        input: Box<Plan>,
        row: Binding,
        predicate: Expr,
    },
    Project {
        input: Box<Plan>,
        row: Binding,
        fields: Vec<NamedExpr>,
    },
    Join {
        left: Box<Plan>,
        right: Box<Plan>,
        left_row: Binding,
        right_row: Binding,
        right_name: String,
        kind: JoinKind,
        on: Expr,
    },
    Expand {
        input: Box<Plan>,
        row: Binding,
        list: Expr,
        name: String,
    },
    Aggregate {
        input: Box<Plan>,
        row: Binding,
        keys: Vec<NamedExpr>,
        aggregates: Vec<NamedAggregate>,
    },
    Distinct(Box<Plan>),
    Order {
        input: Box<Plan>,
        row: Binding,
        keys: Vec<OrderKey>,
        limit: Option<u64>,
    },
    Limit {
        input: Box<Plan>,
        count: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderKey {
    pub expr: Expr,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedAggregate {
    pub name: String,
    pub ty: Type,
    pub function: Aggregate,
    pub argument: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aggregate {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Collect,
}

impl Plan {
    pub fn scan(name: impl Into<String>, schema: Schema) -> Self {
        Self {
            schema,
            node: Relation::Scan(name.into()),
        }
    }

    pub fn filter(self, row: Binding, predicate: Expr) -> Self {
        Self {
            schema: self.schema.clone(),
            node: Relation::Filter {
                input: Box::new(self),
                row,
                predicate,
            },
        }
    }

    pub fn project(self, row: Binding, fields: Vec<NamedExpr>) -> Self {
        Self {
            schema: schema(&fields),
            node: Relation::Project {
                input: Box::new(self),
                row,
                fields,
            },
        }
    }
}

fn print_field(f: &mut fmt::Formatter<'_>, field: &NamedExpr, depth: usize) -> fmt::Result {
    if f.alternate() {
        write!(f, "{} = ", display_name(&field.name))?;
    } else {
        write!(f, "{} = ", field.name)?;
    }
    field.expr.explain(f, depth)
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.explain(f, 0)
    }
}

impl Expr {
    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        let concise = f.alternate();
        match &self.node {
            Expression::Literal(value) if concise => match value {
                Literal::Null => write!(f, "null")?,
                Literal::Boolean(value) => write!(f, "{value}")?,
                Literal::Integer(value) => write!(f, "{value}")?,
                Literal::Decimal(value) | Literal::Float(value) => write!(f, "{value}")?,
                Literal::String(value) => write!(f, "{value:?}")?,
            },
            Expression::Literal(value) => write!(f, "{value:?}")?,
            Expression::Ref(binding) => write!(f, "{binding}")?,
            Expression::Field(input, name) => {
                if concise {
                    input.explain(f, depth)?;
                    write!(f, ".{}", display_name(name))?;
                } else {
                    write!(f, "field({input}, {name:?})")?;
                }
            }
            Expression::Index(input, index) => {
                if concise {
                    input.explain(f, depth)?;
                    write!(f, "[{index}]")?;
                } else {
                    write!(f, "index({input}, {index})")?;
                }
            }
            Expression::Collect(plan) => {
                writeln!(f, "collect(")?;
                plan.explain(f, if concise { depth + 1 } else { 2 })?;
                if concise {
                    write!(f, "{:width$}", "", width = depth * 2)?;
                }
                write!(f, ")")?;
            }
            Expression::Unary(operator, input) if concise => {
                let (prefix, suffix) = match operator {
                    Unary::Plus => ("+", ""),
                    Unary::Minus => ("-", ""),
                    Unary::Not => ("not ", ""),
                    Unary::IsNull => ("", " is null"),
                    Unary::IsNotNull => ("", " is not null"),
                };
                write!(f, "({prefix}")?;
                input.explain(f, depth)?;
                write!(f, "{suffix})")?;
            }
            Expression::Unary(operator, input) => write!(f, "{operator:?}({input})")?,
            Expression::Binary(operator, left, right) if concise => {
                let symbol = match operator {
                    Binary::Add => "+",
                    Binary::Sub => "-",
                    Binary::Mul => "*",
                    Binary::Div => "/",
                    Binary::Quotient => "//",
                    Binary::Remainder => "%",
                    Binary::Eq => "==",
                    Binary::Ne => "!=",
                    Binary::Lt => "<",
                    Binary::Le => "<=",
                    Binary::Gt => ">",
                    Binary::Ge => ">=",
                    Binary::And => "and",
                    Binary::Or => "or",
                };
                write!(f, "(")?;
                left.explain(f, depth)?;
                write!(f, " {symbol} ")?;
                right.explain(f, depth)?;
                write!(f, ")")?;
            }
            Expression::Binary(operator, left, right) => {
                write!(f, "{operator:?}({left}, {right})")?
            }
            Expression::Object(fields) => {
                write!(f, "{{")?;
                comma(f, fields, |f, field| print_field(f, field, depth))?;
                write!(f, "}}")?;
            }
            Expression::List(items) => {
                write!(f, "[")?;
                comma(f, items, |f, item| item.explain(f, depth))?;
                write!(f, "]")?;
            }
            Expression::Map { input, item, body } | Expression::Construct { input, item, body } => {
                let operation = if matches!(self.node, Expression::Map { .. }) {
                    "map"
                } else {
                    "construct"
                };
                write!(f, "{operation}(")?;
                input.explain(f, depth)?;
                write!(f, ", {item} => ")?;
                body.explain(f, depth)?;
                write!(f, ")")?;
            }
            Expression::Flatten(input) | Expression::Length(input) | Expression::Year(input) => {
                let function = match self.node {
                    Expression::Flatten(_) => "flatten",
                    Expression::Length(_) => "length",
                    _ => "year",
                };
                write!(f, "{function}(")?;
                input.explain(f, depth)?;
                write!(f, ")")?;
            }
            Expression::Convert(input) => write!(f, "convert({input}, {:#})", self.ty)?,
        }
        if !concise {
            write!(f, ": {}", self.ty)?;
        }
        Ok(())
    }
}

impl Plan {
    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        let concise = f.alternate();
        write!(f, "{:width$}", "", width = depth * 2)?;
        match &self.node {
            Relation::Scan(name) if concise => writeln!(f, "Scan {name:?}"),
            Relation::Scan(name) => writeln!(
                f,
                "Scan {name:?} -> Bag<{}>",
                Type::object(self.schema.clone(), false)
            ),
            Relation::Named { name, input } => {
                writeln!(f, "Named {name:?}")?;
                input.explain(f, depth + 1)
            }
            Relation::Filter {
                input,
                row,
                predicate,
            } => {
                write!(f, "Filter {row} where ")?;
                predicate.explain(f, depth)?;
                writeln!(f)?;
                input.explain(f, depth + 1)
            }
            Relation::Project { input, row, fields } => {
                if concise {
                    writeln!(f, "Project {row}")?;
                } else {
                    writeln!(
                        f,
                        "Project {row} -> Bag<{}>",
                        Type::object(self.schema.clone(), false)
                    )?;
                }
                for field in fields {
                    write!(f, "{:width$}", "", width = depth * 2 + 2)?;
                    print_field(f, field, depth + 1)?;
                    writeln!(f)?;
                }
                input.explain(f, depth + 1)
            }
            Relation::Join {
                left,
                right,
                left_row,
                right_row,
                right_name,
                kind,
                on,
            } => {
                write!(f, "{kind:?} join {left_row}, {right_row} as ")?;
                if concise {
                    write!(f, "{}", display_name(right_name))?;
                } else {
                    write!(f, "{right_name}")?;
                }
                write!(f, " on ")?;
                on.explain(f, depth)?;
                writeln!(f)?;
                left.explain(f, depth + 1)?;
                right.explain(f, depth + 1)
            }
            Relation::Expand {
                input,
                row,
                list,
                name,
            } => {
                write!(f, "Expand {row} ")?;
                list.explain(f, depth)?;
                if concise {
                    writeln!(f, " as {}", display_name(name))?;
                } else {
                    writeln!(f, " as {name}")?;
                }
                input.explain(f, depth + 1)
            }
            Relation::Aggregate {
                input,
                row,
                keys,
                aggregates,
            } => {
                if keys.is_empty() {
                    writeln!(f, "Stats {row}")?;
                } else if concise {
                    write!(f, "Group {row} by ")?;
                    comma(f, keys, |f, key| print_field(f, key, depth))?;
                    writeln!(f)?;
                } else {
                    write!(f, "Aggregate {row} keys [")?;
                    comma(f, keys, |f, key| print_field(f, key, depth))?;
                    writeln!(f, "]")?;
                }
                for aggregate in aggregates {
                    write!(f, "{:width$}", "", width = depth * 2 + 2)?;
                    if concise {
                        let function = match aggregate.function {
                            Aggregate::Count => "count",
                            Aggregate::Sum => "sum",
                            Aggregate::Avg => "avg",
                            Aggregate::Min => "min",
                            Aggregate::Max => "max",
                            Aggregate::Collect => "collect",
                        };
                        write!(f, "{} = {function}(", display_name(&aggregate.name))?;
                    } else {
                        write!(f, "{} = {:?}(", aggregate.name, aggregate.function)?;
                    }
                    if let Some(argument) = &aggregate.argument {
                        argument.explain(f, depth + 1)?;
                    }
                    if concise {
                        writeln!(f, ")")?;
                    } else {
                        writeln!(f, "): {}", aggregate.ty)?;
                    }
                }
                input.explain(f, depth + 1)
            }
            Relation::Distinct(input) => {
                writeln!(f, "Distinct")?;
                input.explain(f, depth + 1)
            }
            Relation::Order {
                input,
                row,
                keys,
                limit,
            } => {
                write!(f, "Order {row} by ")?;
                comma(f, keys, |f, key| {
                    let direction = if key.descending { "desc" } else { "asc" };
                    key.expr.explain(f, depth)?;
                    write!(f, " {direction}")
                })?;
                if let Some(count) = limit {
                    write!(f, " limit {count}")?;
                }
                writeln!(f)?;
                input.explain(f, depth + 1)
            }
            Relation::Limit { input, count } => {
                writeln!(f, "Limit {count}")?;
                input.explain(f, depth + 1)
            }
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.explain(f, 0)?;
        if f.alternate() {
            writeln!(
                f,
                "Result: Bag<{:#}>",
                Type::object(self.schema.clone(), false)
            )?;
        }
        Ok(())
    }
}
