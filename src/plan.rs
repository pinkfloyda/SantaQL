//! Engine-independent data types, resolved expressions, and relation operators.

use std::{collections::BTreeMap, fmt, sync::Arc};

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
    Decimal,
    String,
    Object(Schema),
    List(Box<Type>),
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
        matches!(self.kind, Kind::Integer | Kind::Decimal)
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

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Null => return write!(f, "Null"),
            Kind::Boolean => write!(f, "Boolean")?,
            Kind::Integer => write!(f, "Integer")?,
            Kind::Decimal => write!(f, "Decimal")?,
            Kind::String => write!(f, "String")?,
            Kind::Object(fields) => {
                write!(f, "{{")?;
                comma(f, fields, |f, field| {
                    write!(f, "{}: {}", field.name, field.ty)
                })?;
                write!(f, "}}")?;
            }
            Kind::List(element) => write!(f, "List<{element}>")?,
        }
        if self.nullable {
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
    String(String),
}

impl Literal {
    pub fn ty(&self) -> Type {
        match self {
            Self::Null => Type::new(Kind::Null, true),
            Self::Boolean(_) => Type::new(Kind::Boolean, false),
            Self::Integer(_) => Type::new(Kind::Integer, false),
            Self::Decimal(_) => Type::new(Kind::Decimal, false),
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
    Unnest {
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
    pub order_by: Vec<Expr>,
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

fn print_field(f: &mut fmt::Formatter<'_>, field: &NamedExpr) -> fmt::Result {
    write!(f, "{} = {}", field.name, field.expr)
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.node {
            Expression::Literal(value) => write!(f, "{value:?}")?,
            Expression::Ref(binding) => write!(f, "{binding}")?,
            Expression::Field(input, name) => write!(f, "field({input}, {name:?})")?,
            Expression::Unary(operator, input) => write!(f, "{operator:?}({input})")?,
            Expression::Binary(operator, left, right) => {
                write!(f, "{operator:?}({left}, {right})")?
            }
            Expression::Object(fields) => {
                write!(f, "{{")?;
                comma(f, fields, print_field)?;
                write!(f, "}}")?;
            }
            Expression::List(items) => {
                write!(f, "[")?;
                comma(f, items, |f, item| write!(f, "{item}"))?;
                write!(f, "]")?;
            }
            Expression::Map { input, item, body } => write!(f, "map({input}, {item} => {body})")?,
            Expression::Construct { input, item, body } => {
                write!(f, "construct({input}, {item} => {body})")?
            }
            Expression::Flatten(input) => write!(f, "flatten({input})")?,
            Expression::Length(input) => write!(f, "length({input})")?,
        }
        write!(f, ": {}", self.ty)
    }
}

impl Plan {
    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        write!(f, "{:width$}", "", width = depth * 2)?;
        match &self.node {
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
                writeln!(f, "Filter {row} where {predicate}")?;
                input.explain(f, depth + 1)
            }
            Relation::Project { input, row, fields } => {
                writeln!(
                    f,
                    "Project {row} -> Bag<{}>",
                    Type::object(self.schema.clone(), false)
                )?;
                for field in fields {
                    writeln!(
                        f,
                        "{:width$}{} = {}",
                        "",
                        field.name,
                        field.expr,
                        width = depth * 2 + 2
                    )?;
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
                writeln!(
                    f,
                    "{kind:?} join {left_row}, {right_row} as {right_name} on {on}"
                )?;
                left.explain(f, depth + 1)?;
                right.explain(f, depth + 1)
            }
            Relation::Unnest {
                input,
                row,
                list,
                name,
            } => {
                writeln!(f, "Unnest {row} {list} as {name}")?;
                input.explain(f, depth + 1)
            }
            Relation::Aggregate {
                input,
                row,
                keys,
                aggregates,
            } => {
                write!(f, "Aggregate {row} keys [")?;
                comma(f, keys, print_field)?;
                writeln!(f, "]")?;
                for aggregate in aggregates {
                    write!(
                        f,
                        "{:width$}{} = {:?}(",
                        "",
                        aggregate.name,
                        aggregate.function,
                        width = depth * 2 + 2
                    )?;
                    if let Some(argument) = &aggregate.argument {
                        write!(f, "{argument}")?;
                    }
                    if !aggregate.order_by.is_empty() {
                        write!(f, " order by ")?;
                        comma(f, &aggregate.order_by, |f, key| write!(f, "{key}"))?;
                    }
                    writeln!(f, "): {}", aggregate.ty)?;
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
                    write!(f, "{} {direction}", key.expr)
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
        self.explain(f, 0)
    }
}
