use std::collections::BTreeMap;

use crate::{Error, Result, plan::*};

pub(super) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(super) fn string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub(super) fn data_type(ty: &Type) -> String {
    match &ty.kind {
        Kind::Null | Kind::String => "VARCHAR".into(),
        Kind::Boolean => "BOOLEAN".into(),
        Kind::Integer => "BIGINT".into(),
        Kind::Decimal => "DECIMAL(38,9)".into(),
        Kind::List(element) => format!("{}[]", data_type(element)),
        Kind::Object(fields) if fields.is_empty() => "JSON".into(),
        Kind::Object(fields) => {
            let fields = fields
                .iter()
                .map(|field| format!("{} {}", ident(&field.name), data_type(&field.ty)))
                .collect::<Vec<_>>();
            format!("STRUCT({})", fields.join(", "))
        }
    }
}

pub(super) fn cast(value: &str, ty: &Type) -> String {
    format!("CAST({value} AS {})", data_type(ty))
}

pub(super) fn row_struct(alias: &str, fields: &[Field]) -> String {
    let items = fields
        .iter()
        .map(|field| {
            let field = ident(&field.name);
            format!("{field} := {alias}.{field}")
        })
        .collect::<Vec<_>>();
    format!("struct_pack({})", items.join(", "))
}

#[derive(Clone)]
enum Reference<'a> {
    Row(&'static str, &'a [Field]),
    Value(String),
}

type Scope<'a> = BTreeMap<Binding, Reference<'a>>;

pub(super) fn lower(plan: &Plan, sources: &BTreeMap<String, String>) -> Result<String> {
    let mut translator = Translator {
        sources,
        stages: Vec::new(),
        named: BTreeMap::new(),
        next_local: 0,
    };
    let result = match &plan.node {
        Relation::Order {
            input,
            row,
            keys,
            limit,
        } => translator.order(input, *row, keys, *limit)?,
        _ => format!("SELECT * FROM {}", translator.relation(plan)?),
    };
    Ok(format!("WITH\n{}\n{result}", translator.stages.join(",\n")))
}

struct Translator<'a> {
    sources: &'a BTreeMap<String, String>,
    stages: Vec<String>,
    named: BTreeMap<String, String>,
    next_local: u32,
}

impl Translator<'_> {
    fn local(&mut self) -> String {
        let name = format!("santa_value_{}", self.next_local);
        self.next_local += 1;
        name
    }

    fn materialize(&mut self, select: String) -> String {
        let relation = format!("santa_stage_{}", self.stages.len());
        self.stages
            .push(format!("{relation} AS MATERIALIZED (\n    {select}\n)"));
        relation
    }

    fn relation(&mut self, plan: &Plan) -> Result<String> {
        let select = match &plan.node {
            Relation::Scan(name) => {
                let source = self
                    .sources
                    .get(name)
                    .ok_or_else(|| Error(format!("source {name:?} is not registered")))?;
                let fields = plan
                    .schema
                    .iter()
                    .map(|field| {
                        let name = ident(&field.name);
                        let value = cast(&format!("q.{name}"), &field.ty);
                        format!("{value} AS {name}")
                    })
                    .collect::<Vec<_>>();
                format!("SELECT {} FROM {source} AS q", fields.join(", "))
            }
            Relation::Named { name, input } => {
                if let Some(stage) = self.named.get(name) {
                    return Ok(stage.clone());
                }
                let stage = self.relation(input)?;
                self.named.insert(name.clone(), stage.clone());
                return Ok(stage);
            }
            Relation::Filter {
                input,
                row,
                predicate,
            } => {
                let relation = self.relation(input)?;
                let scope = Scope::from([(*row, Reference::Row("q", &input.schema))]);
                let predicate = self.expr(predicate, &scope)?;
                format!(
                    "SELECT q.* FROM {relation} AS q WHERE CAST(({predicate}) AS BOOLEAN) IS TRUE"
                )
            }
            Relation::Project { input, row, fields } => {
                let relation = self.relation(input)?;
                let scope = Scope::from([(*row, Reference::Row("q", &input.schema))]);
                let fields = self.fields(fields, &scope, " AS ")?;
                format!("SELECT {fields} FROM {relation} AS q")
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
                let left_relation = self.relation(left)?;
                let right_relation = self.relation(right)?;
                let right_record = row_struct("source_row", &right.schema);
                let scope = Scope::from([
                    (*left_row, Reference::Row("q", &left.schema)),
                    (*right_row, Reference::Value("r.santa_row".into())),
                ]);
                let on = self.expr(on, &scope)?;
                let join = if *kind == JoinKind::Left {
                    "LEFT JOIN"
                } else {
                    "JOIN"
                };
                format!(
                    "SELECT q.*, r.santa_row AS {} FROM {left_relation} AS q \
                     {join} (SELECT {right_record} AS santa_row FROM {right_relation} AS source_row) AS r \
                     ON CAST(({on}) AS BOOLEAN) IS TRUE",
                    ident(right_name),
                )
            }
            Relation::Unnest {
                input,
                row,
                list,
                name,
            } => {
                let relation = self.relation(input)?;
                let scope = Scope::from([(*row, Reference::Row("q", &input.schema))]);
                let list = self.expr(list, &scope)?;
                format!(
                    "SELECT q.*, e.item AS {} FROM {relation} AS q CROSS JOIN LATERAL unnest({list}) AS e(item)",
                    ident(name)
                )
            }
            Relation::Aggregate {
                input,
                row,
                keys,
                aggregates,
            } => {
                let relation = self.relation(input)?;
                let scope = Scope::from([(*row, Reference::Row("q", &input.schema))]);
                let aggregates = aggregates
                    .iter()
                    .map(|aggregate| self.aggregate(aggregate, &scope))
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
                if keys.is_empty() {
                    format!("SELECT {aggregates} FROM {relation} AS q")
                } else {
                    let group = (1..=keys.len())
                        .map(|item| item.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let keys = self.fields(keys, &scope, " AS ")?;
                    format!("SELECT {keys}, {aggregates} FROM {relation} AS q GROUP BY {group}")
                }
            }
            Relation::Distinct(input) => {
                let relation = self.relation(input)?;
                format!("SELECT DISTINCT * FROM {relation}")
            }
            Relation::Order {
                input,
                row,
                keys,
                limit,
            } => self.order(input, *row, keys, *limit)?,
            Relation::Limit { input, count } => {
                let relation = self.relation(input)?;
                format!("SELECT * FROM {relation} LIMIT {count}")
            }
        };
        Ok(self.materialize(select))
    }

    fn order(
        &mut self,
        input: &Plan,
        row: Binding,
        keys: &[OrderKey],
        limit: Option<u64>,
    ) -> Result<String> {
        let relation = self.relation(input)?;
        let scope = Scope::from([(row, Reference::Row("q", &input.schema))]);
        let mut ordering = Vec::new();
        for key in keys {
            let direction = if key.descending { "DESC" } else { "ASC" };
            ordering.push(format!(
                "{} {direction} NULLS LAST",
                self.expr(&key.expr, &scope)?
            ));
        }
        ordering.extend(
            input
                .schema
                .iter()
                .map(|field| format!("q.{} ASC NULLS LAST", ident(&field.name))),
        );
        let limit = limit.map_or_else(String::new, |count| format!(" LIMIT {count}"));
        Ok(format!(
            "SELECT q.* FROM {relation} AS q ORDER BY {}{limit}",
            ordering.join(", ")
        ))
    }

    fn fields(
        &mut self,
        fields: &[NamedExpr],
        scope: &Scope<'_>,
        separator: &str,
    ) -> Result<String> {
        let mut parts = Vec::with_capacity(fields.len());
        for field in fields {
            let name = ident(&field.name);
            let expr = self.expr(&field.expr, scope)?;
            let part = if separator == " AS " {
                format!("{expr} AS {name}")
            } else {
                format!("{name} := {expr}")
            };
            parts.push(part);
        }
        Ok(parts.join(", "))
    }

    fn aggregate(&mut self, aggregate: &NamedAggregate, scope: &Scope<'_>) -> Result<String> {
        let argument = aggregate
            .argument
            .as_ref()
            .map(|arg| self.expr(arg, scope))
            .transpose()?
            .unwrap_or_else(|| "*".into());
        let call = match aggregate.function {
            Aggregate::Count => format!("count({argument})"),
            Aggregate::Sum => format!("sum({argument})"),
            Aggregate::Avg => format!("avg({argument})"),
            Aggregate::Min => format!("min({argument})"),
            Aggregate::Max => format!("max({argument})"),
            Aggregate::Collect => {
                let mut order = aggregate
                    .order_by
                    .iter()
                    .map(|value| Ok(format!("{} ASC NULLS LAST", self.expr(value, scope)?)))
                    .collect::<Result<Vec<_>>>()?;
                order.push(format!("{argument} ASC NULLS LAST"));
                let empty = cast("[]", &aggregate.ty);
                format!(
                    "coalesce(list({argument} ORDER BY {}), {empty})",
                    order.join(", ")
                )
            }
        };
        Ok(format!(
            "{} AS {}",
            cast(&call, &aggregate.ty),
            ident(&aggregate.name)
        ))
    }

    fn expr(&mut self, expr: &Expr, scope: &Scope<'_>) -> Result<String> {
        Ok(match &expr.node {
            Expression::Literal(literal) => match literal {
                Literal::Null => "NULL".into(),
                Literal::Boolean(value) => value.to_string(),
                Literal::Integer(value) => cast(&string(&value.to_string()), &expr.ty),
                Literal::Decimal(value) => cast(&string(value), &expr.ty),
                Literal::String(value) => string(value),
            },
            Expression::Ref(binding) => match scope.get(binding) {
                Some(Reference::Row(alias, fields)) => row_struct(alias, fields),
                Some(Reference::Value(value)) => value.clone(),
                None => return Err(Error(format!("unresolved plan binding {binding}"))),
            },
            Expression::Field(receiver, name) => {
                if let Expression::Ref(binding) = receiver.node
                    && let Some(Reference::Row(row, _)) = scope.get(&binding)
                {
                    return Ok(format!("{row}.{}", ident(name)));
                }
                let receiver = self.expr(receiver, scope)?;
                format!("struct_extract({receiver}, {})", string(name))
            }
            Expression::Unary(operator, input) => {
                let mut value = self.expr(input, scope)?;
                if input.ty.kind == Kind::Null
                    && matches!(operator, Unary::Plus | Unary::Minus | Unary::Not)
                {
                    value = cast(&value, &expr.ty);
                }
                match operator {
                    Unary::Plus => value,
                    Unary::Minus => format!("(-({value}))"),
                    Unary::Not => format!("(NOT ({value}))"),
                    Unary::IsNull => format!("(({value}) IS NULL)"),
                    Unary::IsNotNull => format!("(({value}) IS NOT NULL)"),
                }
            }
            Expression::Binary(operator, left, right) => {
                let left_sql = self.expr(left, scope)?;
                let right_sql = self.expr(right, scope)?;
                let fallback = Type::new(Kind::Integer, true);
                let null_type = match operator {
                    Binary::And | Binary::Or => &expr.ty,
                    _ if left.ty.kind != Kind::Null => &left.ty,
                    _ if right.ty.kind != Kind::Null => &right.ty,
                    _ if expr.ty.numeric() => &expr.ty,
                    _ => &fallback,
                };
                let left_sql = if left.ty.kind == Kind::Null {
                    cast(&left_sql, null_type)
                } else {
                    left_sql
                };
                let right_sql = if right.ty.kind == Kind::Null {
                    cast(&right_sql, null_type)
                } else {
                    right_sql
                };
                self.binary(*operator, &left_sql, &right_sql, &expr.ty)
            }
            Expression::Object(fields) => {
                format!("struct_pack({})", self.fields(fields, scope, ":=")?)
            }
            Expression::List(items) => {
                let Kind::List(element) = &expr.ty.kind else {
                    return Err(Error("List expression is missing its element type".into()));
                };
                let items = items
                    .iter()
                    .map(|item| Ok(cast(&self.expr(item, scope)?, element)))
                    .collect::<Result<Vec<_>>>()?;
                cast(&format!("[{}]", items.join(", ")), &expr.ty)
            }
            Expression::Map { input, item, body } | Expression::Construct { input, item, body } => {
                let value = self.expr(input, scope)?;
                let local = self.local();
                let mut scope = scope.clone();
                scope.insert(*item, Reference::Value(local.clone()));
                let body = self.expr(body, &scope)?;
                let (values, suffix) = if matches!(expr.node, Expression::Map { .. }) {
                    (value, "")
                } else {
                    (format!("[{value}]"), "[1]")
                };
                format!(
                    "(list_transform({values}, lambda {local}: CASE WHEN {local} IS NULL THEN NULL ELSE {body} END)){suffix}"
                )
            }
            Expression::Flatten(input) => {
                let values = self.expr(input, scope)?;
                let local = self.local();
                let null_item = cast("[NULL]", &expr.ty);
                format!(
                    "flatten(list_transform({values}, lambda {local}: coalesce({local}, {null_item})))"
                )
            }
            Expression::Length(input) => format!("len({})", self.expr(input, scope)?),
        })
    }

    fn binary(&mut self, operator: Binary, left: &str, right: &str, ty: &Type) -> String {
        use Binary::*;
        let symbol = match operator {
            And | Or => {
                // Put the right expression inside a selected CASE branch.
                let value = self.local();
                let (skip, sql) = if operator == And {
                    ("FALSE", "AND")
                } else {
                    ("TRUE", "OR")
                };
                return format!(
                    "(list_transform([CAST({left} AS BOOLEAN)], lambda {value}: \
                     CASE WHEN {value} IS {skip} THEN {skip} ELSE {value} {sql} CAST({right} AS BOOLEAN) END))[1]"
                );
            }
            Div | Quotient | Remainder => {
                // Evaluate both operands once before applying the null and zero rules.
                let value = self.local();
                let (l, r) = (format!("{value}.l"), format!("{value}.r"));
                let division = match operator {
                    Div => format!("({l} / {r})"),
                    Quotient => format!("(CAST({l} AS HUGEINT) // CAST({r} AS HUGEINT))"),
                    Remainder => format!("(CAST({l} AS HUGEINT) % CAST({r} AS HUGEINT))"),
                    _ => unreachable!(),
                };
                return format!(
                    "(list_transform([struct_pack(l := {left}, r := {right})], lambda {value}: \
                     CASE WHEN {l} IS NULL OR {r} IS NULL THEN NULL WHEN {r} = 0 THEN error('division by zero') ELSE {} END))[1]",
                    cast(&division, ty),
                );
            }
            Add if ty.kind == Kind::String => "||",
            Add => "+",
            Sub => "-",
            Mul => "*",
            Eq => "=",
            Ne => "<>",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
        };
        let sql = format!("(({left}) {symbol} ({right}))");
        if matches!(operator, Add | Sub | Mul) && ty.kind == Kind::Decimal {
            cast(&sql, ty)
        } else {
            sql
        }
    }
}
