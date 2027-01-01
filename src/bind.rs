use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{
    Error, Result, error,
    parser::{self, Alias, Stage, Value},
    plan::*,
};

pub fn compile(query: &str, catalog: &Catalog) -> Result<Plan> {
    compile_with_unavailable(query, catalog, &BTreeMap::new())
}

pub(crate) fn compile_with_unavailable(
    query: &str,
    catalog: &Catalog,
    unavailable: &BTreeMap<String, Error>,
) -> Result<Plan> {
    let document = parser::parse(query)?;
    let mut binder = Binder {
        catalog,
        unavailable,
        named: BTreeMap::new(),
        next: 0,
    };
    for (name, query) in document.bindings {
        if binder.named.contains_key(&name) || catalog.contains_key(&name) {
            return error(format!("relation name {name:?} is already defined"));
        }
        let plan = Arc::new(binder.query(query, None)?);
        binder.named.insert(name, plan);
    }
    binder.query(document.result, None)
}

struct Binder<'a> {
    catalog: &'a Catalog,
    unavailable: &'a BTreeMap<String, Error>,
    named: BTreeMap<String, Arc<Plan>>,
    next: u32,
}

#[derive(Clone)]
struct Scope {
    row: Expr,
    aliases: BTreeMap<String, Expr>,
}

impl Scope {
    fn new(row: Expr) -> Self {
        Self {
            row,
            aliases: BTreeMap::new(),
        }
    }

    fn with_row(&self, row: Expr) -> Self {
        Self {
            row,
            aliases: self.aliases.clone(),
        }
    }

    fn bind(&mut self, name: String, value: Expr) -> Result<()> {
        if self.aliases.contains_key(&name) || object_field(&self.row.ty, &name).is_some() {
            return error(format!(
                "alias {name:?} conflicts with an input field or active alias"
            ));
        }
        self.aliases.insert(name, value);
        Ok(())
    }

    fn name(&self, name: &str, direct: bool) -> Result<Expr> {
        let alias = self.aliases.get(name);
        if let Some(field) = object_field(&self.row.ty, name) {
            if alias.is_some() {
                return error(format!("ambiguous field or enclosing alias {name:?}"));
            }
            return Ok(Expr::field(self.row.clone(), field));
        }
        if !direct && let Some(alias) = alias {
            return Ok(alias.clone());
        }
        error(format!("unknown input field or alias {name:?}"))
    }
}

fn object_field<'a>(ty: &'a Type, name: &str) -> Option<&'a Field> {
    let Kind::Object(fields) = &ty.kind else {
        return None;
    };
    fields.iter().find(|field| field.name == name)
}

fn checked_fields(names: impl IntoIterator<Item = impl AsRef<str>>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        let name = name.as_ref();
        if !seen.insert(name.to_owned()) {
            return error(format!("duplicate output field {name:?}"));
        }
    }
    Ok(())
}

fn check_group_key(key: &NamedExpr) -> Result<()> {
    let hint = match key.expr.ty.kind {
        Kind::Object(_) => "Select a scalar field of the Object",
        Kind::List(_) => "Use expand before grouping by a List element",
        Kind::Null => "Use a field or expression with a known scalar type",
        _ => return Ok(()),
    };
    error(format!(
        "grouping key {:?} must be scalar. {hint}",
        key.name
    ))
}

impl Binder<'_> {
    fn allocate(&mut self) -> Binding {
        let binding = Binding(self.next);
        self.next += 1;
        binding
    }

    fn source(&self, name: &str) -> Result<Plan> {
        if let Some(plan) = self.named.get(name) {
            return Ok(Plan {
                schema: plan.schema.clone(),
                node: Relation::Named {
                    name: name.into(),
                    input: plan.clone(),
                },
            });
        }
        let schema = self.catalog.get(name).ok_or_else(|| {
            self.unavailable
                .get(name)
                .map(|error| Error(error.0.clone()))
                .unwrap_or_else(|| Error(format!("unknown relation {name:?}")))
        })?;
        Ok(Plan::scan(name, schema.clone()))
    }

    fn query(&mut self, query: parser::Query, outer: Option<&Scope>) -> Result<Plan> {
        let mut plan = self.source(&query.source)?;
        let mut alias = query.alias;
        if let Some(name) = &alias
            && (plan.schema.iter().any(|field| field.name == *name)
                || outer.is_some_and(|scope| scope.aliases.contains_key(name)))
        {
            return error(format!(
                "row alias {name:?} conflicts with an input field or active alias"
            ));
        }
        for stage in query.stages {
            if matches!(stage, Stage::Distinct) {
                plan = Plan {
                    schema: plan.schema.clone(),
                    node: Relation::Distinct(Box::new(plan)),
                };
                continue;
            }
            let row = self.allocate();
            let input = Expr::reference(row, Type::object(plan.schema.clone(), false));
            let mut scope = match outer {
                Some(parent) => parent.with_row(input),
                None => Scope::new(input),
            };
            if let Some(name) = &alias {
                scope.bind(name.clone(), scope.row.clone())?;
            }
            plan = match stage {
                Stage::Project(fields) => {
                    alias = None;
                    plan.project(row, self.fields(fields, &scope)?)
                }
                Stage::Filter(predicate) => {
                    let predicate = self.value(predicate, &scope)?;
                    boolean(&predicate.ty)?;
                    plan.filter(row, predicate)
                }
                Stage::Join {
                    kind,
                    source,
                    alias: right_name,
                    on,
                } => {
                    alias = None;
                    let right = self.source(&source)?;
                    let right_row = self.allocate();
                    scope.bind(
                        right_name.clone(),
                        Expr::reference(right_row, Type::object(right.schema.clone(), false)),
                    )?;
                    let on = self.value(on, &scope)?;
                    boolean(&on.ty)?;
                    let mut schema = plan.schema.clone();
                    schema.push(Field::new(
                        &right_name,
                        Type::object(right.schema.clone(), kind == JoinKind::Left),
                    ));
                    Plan {
                        schema,
                        node: Relation::Join {
                            left: Box::new(plan),
                            right: Box::new(right),
                            left_row: row,
                            right_row,
                            right_name,
                            kind,
                            on,
                        },
                    }
                }
                Stage::Expand { list, name } => {
                    alias = None;
                    let list = self.value(list, &scope)?;
                    let Kind::List(element) = &list.ty.kind else {
                        return error(format!("expand requires a List, found {}", list.ty));
                    };
                    checked_fields(
                        plan.schema
                            .iter()
                            .map(|field| field.name.as_str())
                            .chain([name.as_str()]),
                    )?;
                    let mut schema = plan.schema.clone();
                    schema.push(Field::new(&name, (**element).clone()));
                    Plan {
                        schema,
                        node: Relation::Expand {
                            input: Box::new(plan),
                            row,
                            list,
                            name,
                        },
                    }
                }
                Stage::Aggregate { keys, values } => {
                    alias = None;
                    let keys = if keys.is_empty() {
                        Vec::new()
                    } else {
                        self.fields(keys, &scope)?
                    };
                    for key in &keys {
                        check_group_key(key)?;
                    }
                    for value in &values {
                        if let parser::Field::Direct(name, None) = value
                            && keys.iter().any(|key| key.name == *name)
                        {
                            return error(format!(
                                "grouping key {name:?} is already in the output. Only add new aggregate fields inside the braces"
                            ));
                        }
                    }
                    let aggregates = self.aggregates(values, &scope)?;
                    checked_fields(
                        keys.iter()
                            .map(|key| key.name.as_str())
                            .chain(aggregates.iter().map(|value| value.name.as_str())),
                    )?;
                    let mut schema = schema(&keys);
                    schema.extend(
                        aggregates
                            .iter()
                            .map(|value| Field::new(&value.name, value.ty.clone())),
                    );
                    Plan {
                        schema,
                        node: Relation::Aggregate {
                            input: Box::new(plan),
                            row,
                            keys,
                            aggregates,
                        },
                    }
                }
                Stage::Order { keys, limit } => {
                    let keys = keys
                        .into_iter()
                        .map(|(value, descending)| {
                            Ok(OrderKey {
                                expr: self.value(value, &scope)?,
                                descending,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Plan {
                        schema: plan.schema.clone(),
                        node: Relation::Order {
                            input: Box::new(plan),
                            row,
                            keys,
                            limit,
                        },
                    }
                }
                Stage::Limit(count) => Plan {
                    schema: plan.schema.clone(),
                    node: Relation::Limit {
                        input: Box::new(plan),
                        count,
                    },
                },
                Stage::Distinct => unreachable!("handled before binding the row"),
            };
        }
        Ok(plan)
    }

    fn fields(&mut self, fields: Vec<parser::Field>, scope: &Scope) -> Result<Vec<NamedExpr>> {
        let mut result = Vec::new();
        for field in fields {
            match field {
                parser::Field::Named(name, value) => {
                    result.push(NamedExpr::new(name, self.value(value, scope)?))
                }
                parser::Field::Direct(name, projection) => {
                    let value = scope.name(&name, true)?;
                    let expr = match projection {
                        Some((alias, fields)) => self.projection(value, alias, fields, scope)?,
                        None => value,
                    };
                    result.push(NamedExpr::new(name, expr));
                }
                parser::Field::Spread(value) => {
                    let value = self.value(value, scope)?;
                    let Kind::Object(fields) = &value.ty.kind else {
                        return error(format!("spread requires an Object, found {}", value.ty));
                    };
                    result.extend(fields.iter().map(|field| {
                        NamedExpr::new(&field.name, Expr::field(value.clone(), field))
                    }));
                }
            }
        }
        if result.is_empty() {
            return error("projection emits no fields");
        }
        checked_fields(result.iter().map(|field| &field.name))?;
        Ok(result)
    }

    fn projection(
        &mut self,
        value: Expr,
        alias: Option<Alias>,
        fields: Vec<parser::Field>,
        scope: &Scope,
    ) -> Result<Expr> {
        let element = match &value.ty.kind {
            Kind::List(element) => Some((**element).clone()),
            _ => None,
        };
        if let Some(alias) = &alias
            && alias.element != element.is_some()
        {
            return error(
                "use [alias] for a List element and a plain alias for a singular receiver",
            );
        }
        let item = self.allocate();
        let reference = Expr::reference(item, element.clone().unwrap_or_else(|| value.ty.clone()));
        let mut child = scope.with_row(reference.clone());
        if let Some(alias) = alias {
            child.bind(alias.name, reference)?;
        }
        let body = Expr::object(self.fields(fields, &child)?);
        Ok(if element.is_some() {
            Expr::map(value, item, body)
        } else {
            Expr::construct(value, item, body)
        })
    }

    fn dot(&mut self, value: Expr, name: &str) -> Result<Expr> {
        if let Kind::List(element) = &value.ty.kind {
            let item = self.allocate();
            let reference = Expr::reference(item, (**element).clone());
            let body = self.dot(reference, name)?;
            return Ok(Expr::map(value, item, body));
        }
        if let Some(field) = object_field(&value.ty, name).cloned() {
            return Ok(Expr::field(value, &field));
        }
        error(format!("cannot resolve field {name:?} on {}", value.ty))
    }

    fn value(&mut self, value: Value, scope: &Scope) -> Result<Expr> {
        let value = self.operand(value, scope)?;
        check_literal(&value)?;
        Ok(value)
    }

    /// Bind a value whose caller decides whether a number literal is a Float.
    fn operand(&mut self, value: Value, scope: &Scope) -> Result<Expr> {
        match value {
            Value::Literal(value) => Ok(Expr::literal(value)),
            Value::Name(name) => scope.name(&name, false),
            Value::Dot(value, name) => {
                let value = self.value(*value, scope)?;
                self.dot(value, &name)
            }
            Value::Index(value, index) => {
                let value = self.value(*value, scope)?;
                let Kind::List(element) = &value.ty.kind else {
                    return error(format!("indexing requires a List, found {}", value.ty));
                };
                Ok(Expr::new(
                    (**element).clone().optional(),
                    Expression::Index(Box::new(value), index),
                ))
            }
            Value::Collect(query) => {
                let plan = self.query(*query, Some(scope))?;
                let row = Type::object(plan.schema.clone(), false);
                Ok(Expr::new(
                    Type::list(row, false),
                    Expression::Collect(Box::new(plan)),
                ))
            }
            Value::Unary(operator @ (Unary::Plus | Unary::Minus), value) => {
                unary(operator, self.operand(*value, scope)?)
            }
            Value::Unary(operator, value) => unary(operator, self.value(*value, scope)?),
            Value::Binary(operator, left, right) => {
                let mut left = self.operand(*left, scope)?;
                let mut right = self.operand(*right, scope)?;
                if left.ty.kind == Kind::Float {
                    float_literal(&mut right)?;
                } else if right.ty.kind == Kind::Float {
                    float_literal(&mut left)?;
                }
                check_literal(&left)?;
                check_literal(&right)?;
                binary(operator, left, right)
            }
            Value::Project(value, alias, fields) => {
                let value = self.value(*value, scope)?;
                self.projection(value, alias, fields, scope)
            }
            Value::Object(fields) => Ok(Expr::object(self.fields(fields, scope)?)),
            Value::List(values) => {
                let mut items: Vec<_> = values
                    .into_iter()
                    .map(|value| self.operand(value, scope))
                    .collect::<Result<_>>()?;
                let mut element: Option<Type> = None;
                for item in &items {
                    element = Some(match element {
                        Some(existing) => common_type(&existing, &item.ty)?,
                        None => item.ty.clone(),
                    });
                }
                let float = element.as_ref().is_some_and(|ty| ty.kind == Kind::Float);
                for item in &mut items {
                    if float {
                        float_literal(item)?;
                    }
                    check_literal(item)?;
                }
                Ok(Expr::new(
                    Type::list(
                        element.unwrap_or_else(|| Type::new(Kind::Null, true)),
                        false,
                    ),
                    Expression::List(items),
                ))
            }
            Value::Call(name, args) => self.call(&name, args, scope),
        }
    }

    fn call(&mut self, name: &str, args: Vec<Value>, scope: &Scope) -> Result<Expr> {
        let conversion = match name {
            "boolean" => Some(Kind::Boolean),
            "float" => Some(Kind::Float),
            "decimal" => Some(Kind::Decimal),
            "date" => Some(Kind::Date),
            "timestamp" => Some(Kind::Timestamp(TimestampPrecision::Microseconds)),
            "timestamp_ns" => Some(Kind::Timestamp(TimestampPrecision::Nanoseconds)),
            "timestamp_tz" => Some(Kind::TimestampTz),
            _ => None,
        };
        if conversion.is_none() && !matches!(name, "flatten" | "length" | "year") {
            return error(format!("unknown value function {name:?}"));
        }
        let [arg] =
            <[_; 1]>::try_from(args).map_err(|_| Error(format!("{name} requires one argument")))?;
        let mut arg = self.operand(arg, scope)?;
        if conversion == Some(Kind::Float) {
            float_literal(&mut arg)?;
        }
        check_literal(&arg)?;
        if let Some(kind) = conversion {
            if !matches!(arg.ty.kind, Kind::String | Kind::Null)
                && !(matches!(kind, Kind::Decimal | Kind::Float) && arg.ty.numeric())
                && !(kind == Kind::Boolean && arg.ty.kind == Kind::Boolean)
            {
                return error(format!("{name} does not accept {}", arg.ty));
            }
            return Ok(Expr::new(
                Type::new(kind, arg.ty.nullable),
                Expression::Convert(Box::new(arg)),
            ));
        }
        match (name, &arg.ty.kind) {
            ("flatten", Kind::List(inner)) => {
                let Kind::List(element) = &inner.kind else {
                    return error(format!(
                        "flatten requires a List of Lists, found {}",
                        arg.ty
                    ));
                };
                let mut element = (**element).clone();
                element.nullable |= inner.nullable;
                Ok(Expr::new(
                    Type::list(element, arg.ty.nullable),
                    Expression::Flatten(Box::new(arg)),
                ))
            }
            ("length", Kind::List(_) | Kind::String) => Ok(Expr::new(
                Type::new(Kind::Integer, arg.ty.nullable),
                Expression::Length(Box::new(arg)),
            )),
            // An infinite date has no year, so the result is always nullable.
            ("year", Kind::Date | Kind::Timestamp(_) | Kind::Null) => Ok(Expr::new(
                Type::new(Kind::Integer, true),
                Expression::Year(Box::new(arg)),
            )),
            ("year", Kind::TimestampTz) => {
                error("year does not accept TimestampTZ because the year depends on the time zone")
            }
            ("year", Kind::String) => error(
                "year requires a Date or Timestamp, found String; convert it with date(...) or timestamp(...)",
            ),
            ("year", _) => error(format!(
                "year requires a Date or Timestamp, found {}",
                arg.ty
            )),
            _ => error(format!("{name} does not accept {}", arg.ty)),
        }
    }

    fn aggregates(
        &mut self,
        fields: Vec<parser::Field>,
        scope: &Scope,
    ) -> Result<Vec<NamedAggregate>> {
        fields
            .into_iter()
            .map(|field| {
                let parser::Field::Named(name, Value::Call(function_name, args)) = field else {
                    return error("aggregate fields must use the form name: function(arguments)");
                };
                let function = match function_name.as_str() {
                    "count" => Aggregate::Count,
                    "sum" => Aggregate::Sum,
                    "avg" => Aggregate::Avg,
                    "min" => Aggregate::Min,
                    "max" => Aggregate::Max,
                    "collect" => Aggregate::Collect,
                    _ => return error(format!("unknown aggregate {function_name:?}")),
                };
                if function == Aggregate::Collect && args.len() != 1 {
                    return error("collect requires exactly one value argument");
                }
                if args.len() > 1 {
                    return error("invalid aggregate arguments");
                }
                let argument = args
                    .into_iter()
                    .next()
                    .map(|value| self.value(value, scope))
                    .transpose()?;
                let ty = match (function, &argument) {
                    (Aggregate::Count, _) => Type::new(Kind::Integer, false),
                    (Aggregate::Sum, Some(arg)) if arg.ty.numeric() => arg.ty.sum_result(),
                    (Aggregate::Avg, Some(arg)) if arg.ty.numeric() => {
                        let kind = if arg.ty.kind == Kind::Float {
                            Kind::Float
                        } else {
                            Kind::Decimal
                        };
                        Type::new(kind, true)
                    }
                    (Aggregate::Sum | Aggregate::Avg, Some(arg)) => {
                        return error(format!(
                            "invalid aggregate arguments: {function_name} requires a numeric argument, found {}",
                            arg.ty
                        ));
                    }
                    (Aggregate::Sum | Aggregate::Avg, None) => {
                        return error(format!("invalid aggregate arguments: {function_name} requires one numeric argument"));
                    }
                    (Aggregate::Min | Aggregate::Max, Some(arg)) if arg.ty.ordered_scalar() => {
                        arg.ty.clone().optional()
                    }
                    (Aggregate::Collect, Some(arg)) => Type::list(arg.ty.clone(), false),
                    _ => return error("invalid aggregate arguments"),
                };
                Ok(NamedAggregate {
                    name,
                    ty,
                    function,
                    argument,
                })
            })
            .collect()
    }
}

/// Read a signed number literal as a Float, without rounding it to Decimal first.
fn float_literal(expr: &mut Expr) -> Result<()> {
    match &mut expr.node {
        Expression::Literal(Literal::Decimal(text)) => {
            let value: f64 = text.parse().expect("decimal token is a number");
            if value.is_infinite() || value == 0.0 && text.contains(|ch| matches!(ch, '1'..='9')) {
                return error(format!("number {text} is out of range for Float"));
            }
            *expr = Expr::literal(Literal::Float(std::mem::take(text)));
        }
        Expression::Unary(Unary::Plus | Unary::Minus, value) => {
            float_literal(value)?;
            expr.ty.kind = value.ty.kind.clone();
        }
        _ => {}
    }
    Ok(())
}

/// Reject a signed number literal that Decimal(38,9) cannot hold exactly.
fn check_literal(expr: &Expr) -> Result<()> {
    match &expr.node {
        Expression::Literal(Literal::Decimal(text)) => {
            let (whole, fraction) = text.split_once('.').expect("decimal token contains a dot");
            if whole.trim_start_matches('0').len() > 29 {
                return error("Decimal literal is out of range for precision 38 and scale 9");
            }
            if fraction.trim_end_matches('0').len() > 9 {
                return error(format!(
                    "number {text} has more than nine decimal places, so Decimal cannot hold it exactly. Use float({text}) if an approximate value is acceptable"
                ));
            }
            Ok(())
        }
        Expression::Unary(Unary::Plus | Unary::Minus, value) => check_literal(value),
        _ => Ok(()),
    }
}

fn common_type(left: &Type, right: &Type) -> Result<Type> {
    let nullable = left.nullable || right.nullable;
    let kind = match (&left.kind, &right.kind) {
        (Kind::Null, kind) | (kind, Kind::Null) => kind.clone(),
        (Kind::Integer, Kind::WideInteger) | (Kind::WideInteger, Kind::Integer) => {
            Kind::WideInteger
        }
        (Kind::Integer | Kind::WideInteger, Kind::Decimal)
        | (Kind::Decimal, Kind::Integer | Kind::WideInteger) => Kind::Decimal,
        (Kind::Integer | Kind::WideInteger | Kind::Decimal, Kind::Float)
        | (Kind::Float, Kind::Integer | Kind::WideInteger | Kind::Decimal) => Kind::Float,
        (Kind::Timestamp(a), Kind::Timestamp(b)) => Kind::Timestamp(*a.max(b)),
        (Kind::Date, Kind::Timestamp(unit)) | (Kind::Timestamp(unit), Kind::Date) => {
            Kind::Timestamp(*unit)
        }
        (Kind::List(left), Kind::List(right)) => Kind::List(Box::new(common_type(left, right)?)),
        (Kind::Object(left), Kind::Object(right))
            if left.len() == right.len()
                && left.iter().zip(right).all(|(l, r)| l.name == r.name) =>
        {
            Kind::Object(
                left.iter()
                    .zip(right)
                    .map(|(l, r)| Ok(Field::new(&l.name, common_type(&l.ty, &r.ty)?)))
                    .collect::<Result<_>>()?,
            )
        }
        (left, right) if left == right => left.clone(),
        _ => return error(format!("incompatible value types {left} and {right}")),
    };
    Ok(Type::new(kind, nullable))
}

fn boolean(ty: &Type) -> Result<()> {
    if matches!(ty.kind, Kind::Boolean | Kind::Null) {
        Ok(())
    } else {
        let hint = if ty.kind == Kind::String {
            "; convert it with boolean(...)"
        } else {
            ""
        };
        error(format!("expected a Boolean, found {ty}{hint}"))
    }
}

fn unary(operator: Unary, operand: Expr) -> Result<Expr> {
    let ty = match operator {
        Unary::Not => {
            boolean(&operand.ty)?;
            Type::new(Kind::Boolean, operand.ty.nullable)
        }
        Unary::IsNull | Unary::IsNotNull => Type::new(Kind::Boolean, false),
        Unary::Plus | Unary::Minus => {
            if !operand.ty.numeric() && operand.ty.kind != Kind::Null {
                return error(format!(
                    "unary arithmetic requires a number, found {}",
                    operand.ty
                ));
            }
            if operand.ty.kind == Kind::Null {
                Type::new(Kind::Integer, true)
            } else {
                operand.ty.clone()
            }
        }
    };
    let expr = Expr::new(ty, Expression::Unary(operator, Box::new(operand)));
    integer_constant(&expr)?;
    Ok(expr)
}

fn binary(operator: Binary, left: Expr, right: Expr) -> Result<Expr> {
    use Binary::*;
    let nullable = left.ty.nullable || right.ty.nullable;
    let common = || common_type(&left.ty, &right.ty);
    let ty = match operator {
        And | Or => {
            boolean(&left.ty)?;
            boolean(&right.ty)?;
            Type::new(Kind::Boolean, nullable)
        }
        Eq | Ne | Lt | Le | Gt | Ge => {
            let compatible = common()?;
            if !(compatible.ordered_scalar()
                || compatible.kind == Kind::Null
                || compatible.kind == Kind::Boolean && matches!(operator, Eq | Ne))
            {
                return error(format!("cannot compare values of type {compatible}"));
            }
            Type::new(Kind::Boolean, nullable)
        }
        Add if common()?.kind == Kind::String => Type::new(Kind::String, nullable),
        Add | Sub | Mul | Div | Quotient | Remainder => {
            let common = common()?;
            if !common.numeric() && common.kind != Kind::Null {
                return error(format!("arithmetic requires numbers, found {common}"));
            }
            if matches!(operator, Quotient | Remainder)
                && matches!(common.kind, Kind::Decimal | Kind::Float)
            {
                return error("integer quotient and remainder require Integer operands");
            }
            let kind = match (operator, common.kind) {
                (Div, Kind::Float) => Kind::Float,
                (Div, _) => Kind::Decimal,
                (_, Kind::Null) => Kind::Integer,
                (_, kind) => kind,
            };
            Type::new(kind, nullable)
        }
    };
    let expr = Expr::new(
        ty,
        Expression::Binary(operator, Box::new(left), Box::new(right)),
    );
    integer_constant(&expr)?;
    Ok(expr)
}

// Recognize literal overflow without folding values or raising runtime division errors.
fn integer_constant(expr: &Expr) -> Result<Option<i64>> {
    use Binary::*;
    let overflow = || Error("Integer constant overflows signed 64-bit range".into());
    match &expr.node {
        Expression::Literal(Literal::Integer(value)) => Ok(Some(*value)),
        Expression::Unary(Unary::Minus, value) => integer_constant(value)?
            .map(|value| value.checked_neg().ok_or_else(overflow))
            .transpose(),
        Expression::Unary(Unary::Plus, value) => integer_constant(value),
        Expression::Binary(operator @ (Add | Sub | Mul | Quotient | Remainder), left, right) => {
            let (Some(left), Some(right)) = (integer_constant(left)?, integer_constant(right)?)
            else {
                return Ok(None);
            };
            let result = match operator {
                Add => left.checked_add(right),
                Sub => left.checked_sub(right),
                Mul => left.checked_mul(right),
                Quotient | Remainder if right == 0 => return Ok(None),
                Quotient => left.checked_div(right),
                Remainder => Some((i128::from(left) % i128::from(right)) as i64),
                _ => unreachable!(),
            };
            Ok(Some(result.ok_or_else(overflow)?))
        }
        _ => Ok(None),
    }
}
