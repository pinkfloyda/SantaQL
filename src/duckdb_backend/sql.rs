use std::collections::{BTreeMap, BTreeSet};

use duckdb::arrow::datatypes::DataType;

use crate::{Error, Result, error, plan::*};

use super::{
    DecimalInput, IntegerInput, Reader, Source, contains_narrow_float, decimal_text_fits,
    total_parquet_cast,
};

pub(super) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(super) fn string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub(super) fn json_needs_tokens(ty: &Type, check_integer: bool) -> bool {
    contains_kind(ty, &Kind::Decimal) || check_integer && contains_kind(ty, &Kind::Integer)
}

pub(super) fn json_token_reader(
    filename: &str,
    path: &str,
    format: &str,
    shared_tokens: bool,
) -> String {
    let row_error = string(&format!("{path}: a relation requires JSON objects as rows"));
    let duplicate = string(&format!("{path}: duplicate key in JSON object"));
    let exact = if shared_tokens {
        format!(", {} AS exact", json_exact("json"))
    } else {
        String::new()
    };
    format!(
        "(SELECT json AS raw{exact} FROM read_json_objects({filename}, format = '{format}')
          WHERE CASE
              WHEN json_type(json) <> 'OBJECT' THEN error({row_error})
              WHEN CASE WHEN contains(json::VARCHAR, ',') THEN CASE
                  WHEN len(json_keys(json)) <> list_unique(json_keys(json)) THEN true
                  WHEN strpos(substr(json::VARCHAR, 2), '{{') > 0 THEN
                      list_contains(list_transform(json_extract(json, '$..*'), lambda child:
                          len(json_keys(child)) <> list_unique(json_keys(child))), true)
                  ELSE false END ELSE false END THEN error({duplicate})
              ELSE true END)"
    )
}

fn json_exact(raw: &str) -> String {
    // The raw reader keeps each record's original bytes. Tokenize the row
    // before JSON extraction can parse its numbers as Double. Entire JSON
    // strings, including escapes, match before the numeric alternative.
    let number = r"-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?";
    let tokens = string(&format!(r#""(?:[^"\\]|\\.)*"|{number}|[^"0-9-]+|."#));
    let number = string(&format!("^(?:{number})$"));
    // DuckDB's JSON parser keeps integers of at most 18 digits exactly. It reads
    // fractions as Double and writes the shortest spelling that gives the same
    // Double, which is the original value for at most 15 digits. This
    // conservative search can also match inside strings.
    let long = (1..=15)
        .map(|whole| format!(r"[0-9]{{{whole}}}\.[0-9]{{{}}}", 16 - whole))
        .collect::<Vec<_>>()
        .join("|");
    let needs_quoting = string(&format!("[0-9][eE][+-]?[0-9]|[0-9]{{19}}|{long}"));
    format!(
        "(CASE WHEN regexp_matches(CAST({raw} AS VARCHAR), {needs_quoting}) THEN CAST(array_to_string(
            list_transform(regexp_extract_all(CAST({raw} AS VARCHAR), {tokens}),
                lambda token: CASE WHEN regexp_full_match(token, {number})
                                   THEN '\"' || token || '\"' ELSE token END), '') AS JSON)
            ELSE {raw} END)"
    )
}

pub(super) fn data_type(ty: &Type) -> String {
    match &ty.kind {
        Kind::Null | Kind::String => "VARCHAR".into(),
        Kind::Boolean => "BOOLEAN".into(),
        Kind::Integer => "BIGINT".into(),
        Kind::WideInteger => "HUGEINT".into(),
        Kind::Decimal => "DECIMAL(38,9)".into(),
        Kind::Float => "DOUBLE".into(),
        Kind::Date => "DATE".into(),
        Kind::Timestamp(unit) => match unit {
            TimestampPrecision::Seconds => "TIMESTAMP_S",
            TimestampPrecision::Milliseconds => "TIMESTAMP_MS",
            TimestampPrecision::Microseconds => "TIMESTAMP",
            TimestampPrecision::Nanoseconds => "TIMESTAMP_NS",
        }
        .into(),
        Kind::TimestampTz => "TIMESTAMPTZ".into(),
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

pub(super) fn json_row(alias: &str, fields: &[Field]) -> String {
    let fields = fields
        .iter()
        .map(|field| {
            let name = ident(&field.name);
            let value = json_value(&format!("{alias}.{name}"), &field.ty, 0);
            format!("{name} := {value}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("struct_pack({fields})")
}

fn json_value(value: &str, ty: &Type, depth: usize) -> String {
    if !contains_kind(ty, &Kind::Float) {
        return value.into();
    }
    match &ty.kind {
        // JSON numbers must be finite. Encode the three special values as
        // strings while retaining them as Float inside the query.
        Kind::Float => format!(
            "CASE WHEN isfinite({value}) THEN to_json({value}) \
             WHEN isnan({value}) THEN to_json('NaN') \
             WHEN {value} > 0 THEN to_json('Infinity') \
             WHEN {value} < 0 THEN to_json('-Infinity') END"
        ),
        Kind::List(element) => {
            let item = format!("santa_json_{depth}");
            let mapped = json_value(&item, element, depth + 1);
            format!("list_transform({value}, lambda {item}: {mapped})")
        }
        Kind::Object(fields) => {
            let fields = fields
                .iter()
                .map(|field| {
                    let access = format!("struct_extract({value}, {})", string(&field.name));
                    let item = json_value(&access, &field.ty, depth + 1);
                    format!("{} := {item}", ident(&field.name))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("CASE WHEN {value} IS NULL THEN NULL ELSE struct_pack({fields}) END")
        }
        _ => unreachable!("only Float and collections containing Float need JSON conversion"),
    }
}

#[derive(Clone)]
enum Reference<'a> {
    Row(String, &'a [Field]),
    Value(String),
}

#[derive(Clone, Default)]
struct Scope<'a> {
    refs: BTreeMap<Binding, Reference<'a>>,
    nested: bool,
    guards: Vec<String>,
    top_n: Option<(Binding, String)>,
    collect_filter: Option<(Binding, String)>,
    /// The row and relation of a top-level projection, whose every row is
    /// evaluated. The relation can be read again.
    parent: Option<(Binding, String)>,
    /// SQL for expressions whose value a stage already holds, by node address.
    computed: BTreeMap<*const Expr, String>,
}

impl Scope<'_> {
    // A scalar subquery may execute before its enclosing CASE. Restrict its
    // input to active branches so skipped rows cannot trigger errors.
    fn guarded_source(&self, source: String) -> String {
        if self.guards.is_empty() {
            source
        } else {
            format!(
                "(SELECT * FROM {source} WHERE {})",
                self.guards.join(" AND ")
            )
        }
    }
}

fn contains_collect(expr: &Expr) -> bool {
    use Expression::*;
    match &expr.node {
        Collect(_) => true,
        Ref(_) | Literal(_) => false,
        Field(e, _) | Index(e, _) | Unary(_, e) | Flatten(e) | Length(e) | Year(e) | Convert(e) => {
            contains_collect(e)
        }
        Binary(_, l, r) => contains_collect(l) || contains_collect(r),
        Object(fields) => fields.iter().any(|f| contains_collect(&f.expr)),
        List(items) => items.iter().any(contains_collect),
        Map { input, body, .. } | Construct { input, body, .. } => {
            contains_collect(input) || contains_collect(body)
        }
    }
}

// DuckDB lambdas cannot contain subqueries or capture columns across query
// levels. In these cases bind values in a SQL subquery instead.
fn needs_subquery(expr: &Expr, scope: &Scope<'_>) -> bool {
    scope.nested || contains_collect(expr)
}

// Binding IDs are unique across the document, including correlated subqueries.
fn row_scope<'a>(outer: &Scope<'a>, row: Binding, fields: &'a [Field]) -> (String, Scope<'a>) {
    let alias = format!("santa_row_{}", row.0);
    let mut scope = outer.clone();
    scope.nested = !outer.refs.is_empty();
    scope
        .refs
        .insert(row, Reference::Row(alias.clone(), fields));
    (alias, scope)
}

pub(super) fn lower(
    plan: &Plan,
    sources: &BTreeMap<String, Source>,
    catalog: &Catalog,
) -> Result<String> {
    let mut translator = Translator {
        sources,
        catalog,
        stages: Vec::new(),
        named: BTreeMap::new(),
        scans: BTreeMap::new(),
        next_local: 0,
        used: used_names(plan),
    };
    let result = match &plan.node {
        Relation::Order {
            input,
            row,
            keys,
            limit,
        } => translator.order(input, *row, keys, *limit, &Scope::default())?,
        _ => format!(
            "SELECT * FROM {}",
            translator.relation(plan, &Scope::default())?
        ),
    };
    if translator.stages.is_empty() {
        Ok(result)
    } else {
        Ok(format!("WITH\n{}\n{result}", translator.stages.join(",\n")))
    }
}

struct Translator<'a> {
    sources: &'a BTreeMap<String, Source>,
    catalog: &'a Catalog,
    stages: Vec<String>,
    named: BTreeMap<String, String>,
    /// The SELECT of each materialized scan, by source name.
    scans: BTreeMap<String, String>,
    next_local: u32,
    /// Field names that can affect the result. Other columns are not
    /// converted, so a value SantaQL cannot represent there does no harm.
    used: BTreeSet<String>,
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

    fn inline_scan(&self, plan: &Plan) -> bool {
        let Relation::Scan(name) = &plan.node else {
            return false;
        };
        self.sources
            .get(name)
            .and_then(Source::parquet_fields)
            .is_some_and(|fields| {
                fields.iter().all(|field| {
                    total_parquet_cast(field.data_type()) || !self.used.contains(field.name())
                })
            })
            && self.catalog.get(name) == Some(&plan.schema)
    }

    fn inline_stage(&self, plan: &Plan, outer: &Scope<'_>) -> bool {
        match &plan.node {
            Relation::Scan(_) => self.inline_scan(plan),
            Relation::Filter {
                input,
                row,
                predicate,
            } => {
                self.inline_stage(input, outer)
                    && simple_filter(predicate, &[(*row, &input.schema)], outer)
            }
            Relation::Project { input, row, fields } => {
                self.inline_stage(input, outer)
                    && fields
                        .iter()
                        .all(|field| direct_field(&field.expr, &[(*row, &input.schema)], outer))
            }
            Relation::Join {
                left,
                right,
                left_row,
                right_row,
                on,
                ..
            } => {
                self.inline_stage(left, outer)
                    && self.inline_stage(right, outer)
                    && simple_filter(
                        on,
                        &[(*left_row, &left.schema), (*right_row, &right.schema)],
                        outer,
                    )
            }
            Relation::Order {
                input, row, keys, ..
            } => {
                !outer.refs.is_empty()
                    && self.inline_stage(input, outer)
                    && keys.iter().all(|key| {
                        (key.expr.ty.ordered_scalar() || key.expr.ty.kind == Kind::Boolean)
                            && direct_field(&key.expr, &[(*row, &input.schema)], outer)
                    })
            }
            Relation::Limit { input, .. } => self.inline_stage(input, outer),
            _ => false,
        }
    }

    fn relation(&mut self, plan: &Plan, outer: &Scope<'_>) -> Result<String> {
        let inline = self.inline_stage(plan, outer);
        let select = match &plan.node {
            Relation::Scan(name) => {
                let source = self
                    .sources
                    .get(name)
                    .ok_or_else(|| Error(format!("source {name:?} is not registered")))?;
                let (reader, inferred_numbers) = source.reader()?;
                let physical = source
                    .parquet_fields()
                    .filter(|_| self.catalog.get(name) == Some(&plan.schema));
                let fields = plan
                    .schema
                    .iter()
                    .map(|field| {
                        let column = ident(&field.name);
                        let value = format!("q.{column}");
                        // The plain JSON reader checks nested values for
                        // duplicate keys only in the columns it reads.
                        let value = if !matches!(source.reader, Reader::Fixed(_))
                            && !self.used.contains(&field.name)
                        {
                            cast("NULL", &field.ty)
                        } else if let Reader::JsonTokens { integer_input, .. } = &source.reader {
                            let path = format!("{}: {}", source.path.display(), field.name);
                            let pointer = json_pointer(&field.name);
                            if let Some(input) = integer_input && field.ty.kind == Kind::Integer {
                                json_top_integer("q.raw", &pointer, &path, *input)
                            } else {
                                self.json_scan_value(
                                    &json_child("q.raw", &field.name),
                                    &json_child("q.exact", &field.name),
                                    &field.ty,
                                    *integer_input,
                                    &path,
                                )
                            }
                        } else if matches!(&source.reader, Reader::Csv { declared_integers, .. }
                            if declared_integers.contains(&field.name))
                        {
                            checked_integer_text(
                                &value,
                                &format!("{}: {}", source.path.display(), field.name),
                                IntegerInput::Declared,
                            )
                        } else if matches!(source.reader, Reader::Csv { .. })
                            && field.ty.kind == Kind::Boolean
                        {
                            checked_boolean(
                                &value,
                                &format!("{}: {}", source.path.display(), field.name),
                            )
                        } else if matches!(source.reader, Reader::Csv { .. })
                            && matches!(field.ty.kind, Kind::Timestamp(_))
                        {
                            checked_timestamp(
                                &value,
                                &field.ty,
                                &format!("{}: {}", source.path.display(), field.name),
                            )
                        } else {
                            let path = format!("{name}.{}", field.name);
                            let data_type = physical
                                .and_then(|fields| fields.find(&field.name))
                                .map(|(_, field)| field.data_type());
                            let converted =
                                self.scan_value(&value, &field.ty, source.decimal_input, &path, data_type);
                            if inferred_numbers.is_some_and(|numbers| numbers.contains(&field.name)) {
                                // A sample or an earlier file version may have
                                // missed padded identifiers. Check the raw text.
                                let message = string(&format!("{path}: CSV value has leading zeros; declare this column as String in its schema sidecar"));
                                let converted = if field.ty.kind == Kind::Integer {
                                    checked_integer_text(
                                        &value,
                                        &format!("{}: {}", source.path.display(), field.name),
                                        IntegerInput::Sampled,
                                    )
                                } else {
                                    converted
                                };
                                format!("CASE WHEN regexp_matches({value}, '^[[:space:]]*[+-]?0[0-9]') THEN error({message}) ELSE {converted} END")
                            } else {
                                converted
                            }
                        };
                        format!("{value} AS {column}")
                    })
                    .collect::<Vec<_>>();
                format!("SELECT {} FROM {reader} AS q", fields.join(", "))
            }
            Relation::Named { name, input } => {
                if let Some(stage) = self.named.get(name) {
                    return Ok(outer.guarded_source(stage.clone()));
                }
                let stage = self.relation(input, &Scope::default())?;
                self.named.insert(name.clone(), stage.clone());
                return Ok(outer.guarded_source(stage));
            }
            Relation::Filter {
                input,
                row,
                predicate,
            } => {
                if !inline
                    && outer.parent.is_none()
                    && let Some(select) = self.split_filter(input, *row, predicate, outer)?
                {
                    return Ok(format!("({select})"));
                }
                let apart = !inline
                    && !outer.refs.is_empty()
                    && matches!(input.node, Relation::Scan(_) | Relation::Named { .. })
                    && !refers_to(predicate, *row);
                if apart {
                    // DuckDB would test the enclosing row even if the child
                    // relation has no row to pair it with.
                    let stage = self.relation(input, &Scope::default())?;
                    let (q, scope) = row_scope(outer, *row, &input.schema);
                    let condition = self.condition(predicate, &scope, false)?;
                    let source = outer.guarded_source(stage.clone());
                    return Ok(format!(
                        "(SELECT {q}.* FROM {source} AS {q} \
                         WHERE CASE WHEN (SELECT count(*) FROM {stage}) > 0 THEN {condition} ELSE false END)"
                    ));
                }
                let mut relation = self.relation(input, outer)?;
                let correlated_key = !outer.refs.is_empty() && lone_equality(predicate, outer);
                if !inline && correlated_key && self.inline_scan(input) {
                    // DuckDB does not move a key that can fail below the scan's
                    // projection, which would leave a cross product. These
                    // casts are total, so reading the scan early adds no error.
                    relation = self.materialize(format!("SELECT * FROM {relation} AS source_row"));
                }
                let (q, scope) = row_scope(outer, *row, &input.schema);
                if !inline
                    && !correlated_key
                    && let Some(select) =
                        self.keyed_filter(input, &relation, *row, predicate, outer, &scope)?
                {
                    return Ok(format!("({select})"));
                }
                if !inline
                    && outer.parent.is_some()
                    && let Some(select) = self.split_filter(input, *row, predicate, outer)?
                {
                    return Ok(format!("({select})"));
                }
                // Expose total correlated scan predicates to DuckDB's join
                // optimizer. Fallible scans still have a materialized input.
                let direct = inline
                    || (!outer.refs.is_empty()
                        && matches!(input.node, Relation::Scan(_))
                        && simple_filter(predicate, &[(*row, &input.schema)], outer))
                    || correlated_key;
                let condition = self.condition(predicate, &scope, direct)?;
                let condition = match &outer.collect_filter {
                    Some((binding, constraint)) if binding == row => {
                        format!("({condition}) AND {constraint}")
                    }
                    _ => condition,
                };
                format!("SELECT {q}.* FROM {relation} AS {q} WHERE {condition}")
            }
            Relation::Project { input, row, fields } => {
                let relation = self.relation(input, outer)?;
                let (q, mut scope) = row_scope(outer, *row, &input.schema);
                if outer.refs.is_empty()
                    && matches!(input.node, Relation::Order { limit: Some(_), .. })
                {
                    // A top-level Order is already a materialized stage. Reuse
                    // those selected rows when pruning an ordered collect.
                    scope.top_n = Some((*row, relation.clone()));
                }
                if outer.refs.is_empty() && self.repeatable(input, outer) {
                    scope.parent = Some((*row, relation.clone()));
                }
                let fields = self.fields(fields, &scope, " AS ")?;
                format!("SELECT {fields} FROM {relation} AS {q}")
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
                let mut left_relation = self.relation(left, outer)?;
                let mut right_relation = self.relation(right, outer)?;
                let right_record = row_struct("source_row", &right.schema);
                let (q, mut scope) = row_scope(outer, *left_row, &left.schema);
                let r = format!("santa_row_{}", right_row.0);
                scope
                    .refs
                    .insert(*right_row, Reference::Value(format!("{r}.santa_row")));
                // A plain condition lets DuckDB hash equality keys. Only the two
                // joined rows may appear, and every operand must be total.
                let rows = [
                    (*left_row, left.schema.as_slice()),
                    (*right_row, right.schema.as_slice()),
                ];
                let total = inline
                    || total_condition(on, &|value| {
                        total_operand(value, &|path| local_path(path, &rows))
                    });
                let direct = total || lone_equality(on, outer);
                let top = outer.refs.is_empty() && outer.guards.is_empty();
                // Keys such as id + 0 can fail, so compute them once per row.
                let operands = if top && !total {
                    computed_keys(on, &rows)
                } else {
                    Default::default()
                };
                let keyed = top
                    .then(|| KeyedCondition::new(on, rows[0], rows[1], &operands))
                    .flatten()
                    .filter(|keyed| {
                        !total
                            || *kind == JoinKind::Left
                                && keyed.splits_left_join(*left_row, *right_row)
                    });
                // DuckDB accepts a subquery in the condition of an inner join only.
                let collects = *kind == JoinKind::Left && contains_collect(on);
                if collects && !outer.refs.is_empty() {
                    return error(
                        "a left join inside a nested query cannot use collect in its condition",
                    );
                }
                if keyed.is_some() || collects {
                    if !self.repeatable(left, outer) {
                        left_relation = self
                            .materialize(format!("SELECT * FROM {left_relation} AS source_row"));
                    }
                    if !self.repeatable(right, outer) {
                        right_relation = self
                            .materialize(format!("SELECT * FROM {right_relation} AS source_row"));
                    }
                    let number = unused_name("santa_number", &left.schema);
                    let held = unused_name("santa_held", &left.schema);
                    if *kind == JoinKind::Left {
                        left_relation = self.materialize(format!(
                            "SELECT *, row_number() OVER () AS {number} FROM {left_relation} AS source_row"
                        ));
                    }
                    let mut sides = [
                        (left_relation.clone(), q.clone()),
                        (
                            format!(
                                "(SELECT {right_record} AS santa_row FROM {right_relation} AS source_row)"
                            ),
                            r.clone(),
                        ),
                    ];
                    let ordered = scope.clone();
                    let mut failed = Vec::new();
                    for (side, operands) in operands.iter().enumerate() {
                        if operands.is_empty() {
                            continue;
                        }
                        let (relation, alias) = sides[side].clone();
                        let mut values = Vec::new();
                        for (number, operand) in operands.iter().enumerate() {
                            values.push(format!("k{number} := {}", self.expr(operand, &ordered)?));
                            scope.computed.insert(
                                std::ptr::from_ref(*operand),
                                format!("struct_extract({alias}.{held}, 'k{number}')"),
                            );
                        }
                        let stage = self.materialize(format!(
                            "SELECT {alias}.*, {} AS {held} FROM {relation} AS {alias}",
                            attempt(&values)
                        ));
                        failed.push((
                            side,
                            self.materialize(format!("SELECT * FROM {stage} WHERE {held} IS NULL")),
                        ));
                        sides[side].0 = format!("(SELECT * FROM {stage} WHERE {held} IS NOT NULL)");
                    }
                    let columns = if *kind == JoinKind::Left {
                        format!("{q}.{number}, {r}.santa_row")
                    } else if operands[0].is_empty() {
                        format!("{q}.*, {r}.santa_row AS {}", ident(right_name))
                    } else {
                        format!(
                            "{q}.* EXCLUDE ({held}), {r}.santa_row AS {}",
                            ident(right_name)
                        )
                    };
                    let condition = match &keyed {
                        Some(keyed) => self.keyed_match(keyed, &scope)?,
                        None => self.condition(on, &scope, false)?,
                    };
                    let mut matches = vec![format!(
                        "SELECT {columns} FROM {} AS {q} JOIN {} AS {r} ON {condition}",
                        sides[0].0, sides[1].0
                    )];
                    if let Some(keyed) = &keyed {
                        matches.extend(self.keyed_checks(keyed, &sides, &columns, &scope)?);
                        // Compare rows whose key failed in order. They add no
                        // matches, but their error may have to appear.
                        for (side, stage) in &failed {
                            let other = &sides[1 - side];
                            let all = self.chain(Binary::And, &keyed.parts, &ordered)?;
                            let (left, right) = if *side == 0 {
                                (stage, &other.0)
                            } else {
                                (&other.0, stage)
                            };
                            matches.push(format!(
                                "SELECT {columns} FROM {left} AS {q} JOIN {right} AS {r} ON ({all}) IS TRUE"
                            ));
                        }
                    }
                    let matches = matches.join(" UNION ALL ");
                    let select = if *kind == JoinKind::Left {
                        // DuckDB compares every pair in a left join whose
                        // condition tests the left row alone. Join inside first.
                        let matches = self.materialize(matches);
                        format!(
                            "SELECT {q}.* EXCLUDE ({number}), {r}.santa_row AS {} \
                             FROM {left_relation} AS {q} LEFT JOIN {matches} AS {r} \
                             ON {q}.{number} = {r}.{number}",
                            ident(right_name)
                        )
                    } else {
                        matches
                    };
                    return Ok(self.materialize(select));
                }
                if top && !total {
                    // DuckDB tests a condition on one relation before the join.
                    // Without rows on the other side there is no pair to test.
                    let uses = [refers_to(on, *left_row), refers_to(on, *right_row)];
                    if uses == [false, true] {
                        if !self.repeatable(left, outer) {
                            left_relation = self.materialize(format!(
                                "SELECT * FROM {left_relation} AS source_row"
                            ));
                        }
                        right_relation = self.materialize(format!(
                            "SELECT * FROM {right_relation} AS source_row WHERE (SELECT count(*) FROM {left_relation}) > 0"
                        ));
                    } else if uses == [true, false] && *kind == JoinKind::Inner {
                        if !self.repeatable(right, outer) {
                            right_relation = self.materialize(format!(
                                "SELECT * FROM {right_relation} AS source_row"
                            ));
                        }
                        left_relation = self.materialize(format!(
                            "SELECT * FROM {left_relation} AS source_row WHERE (SELECT count(*) FROM {right_relation}) > 0"
                        ));
                    }
                }
                let on = self.condition(on, &scope, direct)?;
                let join = if *kind == JoinKind::Left {
                    "LEFT JOIN"
                } else {
                    "JOIN"
                };
                format!(
                    "SELECT {q}.*, {r}.santa_row AS {} FROM {left_relation} AS {q} \
                     {join} (SELECT {right_record} AS santa_row FROM {right_relation} AS source_row) AS {r} \
                     ON {on}",
                    ident(right_name),
                )
            }
            Relation::Expand {
                input,
                row,
                list,
                name,
            } => {
                let relation = self.relation(input, outer)?;
                let (q, scope) = row_scope(outer, *row, &input.schema);
                let list = self.expr(list, &scope)?;
                format!(
                    "SELECT {q}.*, e.item AS {} FROM {relation} AS {q} CROSS JOIN LATERAL unnest({list}) AS e(item)",
                    ident(name)
                )
            }
            Relation::Aggregate {
                input,
                row,
                keys,
                aggregates,
            } => {
                let relation = self.relation(input, outer)?;
                let (q, scope) = row_scope(outer, *row, &input.schema);
                let aggregates = aggregates
                    .iter()
                    .map(|aggregate| self.aggregate(aggregate, &scope))
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
                if keys.is_empty() {
                    format!("SELECT {aggregates} FROM {relation} AS {q}")
                } else {
                    let group = (1..=keys.len())
                        .map(|item| item.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let keys = self.fields(keys, &scope, " AS ")?;
                    format!("SELECT {keys}, {aggregates} FROM {relation} AS {q} GROUP BY {group}")
                }
            }
            Relation::Distinct(input) => {
                let relation = self.relation(input, outer)?;
                format!("SELECT DISTINCT * FROM {relation}")
            }
            Relation::Order {
                input,
                row,
                keys,
                limit,
            } => self.order(input, *row, keys, *limit, outer)?,
            Relation::Limit { input, count } => {
                if let Relation::Project {
                    input: parent,
                    row,
                    fields,
                } = &input.node
                    && self.inline_stage(parent, outer)
                    && fields.iter().any(|field| contains_collect(&field.expr))
                {
                    let (q, scope) = row_scope(outer, *row, &parent.schema);
                    if fields
                        .iter()
                        .all(|field| self.total_limit_value(&field.expr, &scope))
                    {
                        let parent = self.relation(parent, outer)?;
                        let fields = self.fields(fields, &scope, " AS ")?;
                        // Limit the parent Bag before evaluating its total
                        // projections. An outer Order uses its own lowering.
                        return Ok(format!(
                            "(SELECT {fields} FROM (SELECT * FROM {parent} LIMIT {count}) AS {q})"
                        ));
                    }
                }
                let relation = self.relation(input, outer)?;
                match self.file_rows(input, outer)? {
                    // Several threads fill a stage, so its first rows vary. Read
                    // the file's first rows again. Counting the stage keeps an
                    // error in a later row visible.
                    Some(rows) if !inline => format!(
                        "SELECT * FROM {rows} LIMIT (SELECT least(count(*), {count}) FROM {relation})"
                    ),
                    _ => format!("SELECT * FROM {relation} LIMIT {count}"),
                }
            }
        };
        if inline {
            // Leave total operators visible to DuckDB. Fallible stages keep a
            // materialization boundary so a later filter cannot hide errors.
            let relation = format!("({select})");
            return Ok(if matches!(plan.node, Relation::Scan(_)) {
                outer.guarded_source(relation)
            } else {
                relation
            });
        }
        // Correlated stages must stay inside their parent's SQL scope. Only
        // scans and document bindings are independent of the enclosing row.
        if outer.refs.is_empty() || matches!(plan.node, Relation::Scan(_)) {
            if let Relation::Scan(name) = &plan.node {
                self.scans.insert(name.clone(), select.clone());
            }
            Ok(outer.guarded_source(self.materialize(select)))
        } else {
            Ok(format!("({select})"))
        }
    }

    /// SQL that reads a file, with at most projections applied, in file order.
    fn file_rows(&mut self, plan: &Plan, outer: &Scope<'_>) -> Result<Option<String>> {
        if !outer.refs.is_empty() {
            return Ok(None);
        }
        match &plan.node {
            Relation::Scan(name) => match self.scans.get(name) {
                Some(select) => Ok(Some(format!("({select})"))),
                None => self.relation(plan, outer).map(Some),
            },
            Relation::Named { input, .. } => self.file_rows(input, &Scope::default()),
            Relation::Project { input, row, fields }
                if !fields.iter().any(|field| contains_collect(&field.expr)) =>
            {
                let Some(rows) = self.file_rows(input, outer)? else {
                    return Ok(None);
                };
                let (q, scope) = row_scope(outer, *row, &input.schema);
                let fields = self.fields(fields, &scope, " AS ")?;
                Ok(Some(format!("(SELECT {fields} FROM {rows} AS {q})")))
            }
            _ => Ok(None),
        }
    }

    fn total_limit_value(&self, expr: &Expr, scope: &Scope<'_>) -> bool {
        match &expr.node {
            Expression::Collect(plan) => self.inline_stage(plan, scope),
            Expression::Index(input, _) => self.total_limit_value(input, scope),
            _ => direct_field(expr, &[], scope),
        }
    }

    fn ordered_collect_input(
        &mut self,
        ordered: &Plan,
        input: &Plan,
        scope: &Scope<'_>,
    ) -> Result<String> {
        let filter = match &input.node {
            Relation::Project { input, .. } => input,
            _ => input,
        };
        if let Some((parent_binding, parents)) = &scope.top_n
            && let Relation::Filter {
                input: children,
                row,
                predicate,
            } = &filter.node
            && self.inline_scan(children)
            && self.inline_stage(ordered, scope)
        {
            let mut keys = Vec::new();
            collect_equality_keys(predicate, *row, *parent_binding, &mut keys);
            if !keys.is_empty() {
                let conditions = keys
                    .into_iter()
                    .map(|(child, parent)| {
                        format!(
                            "santa_row_{}.{} = selected_parent.{}",
                            row.0,
                            ident(child),
                            ident(parent)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" AND ");
                // The semijoin only prunes children. The original correlation
                // still determines each list, including duplicate parents.
                let mut scope = scope.clone();
                scope.collect_filter = Some((
                    *row,
                    format!(
                        "EXISTS (SELECT 1 FROM {parents} AS selected_parent WHERE {conditions})"
                    ),
                ));
                return self.relation(input, &scope);
            }
        }
        self.relation(input, scope)
    }

    /// Whether the SQL of a relation yields the same rows each time it is read.
    fn repeatable(&self, plan: &Plan, outer: &Scope<'_>) -> bool {
        fn limited(plan: &Plan) -> bool {
            match &plan.node {
                Relation::Limit { .. } => true,
                Relation::Filter { input, .. } | Relation::Project { input, .. } => limited(input),
                Relation::Join { left, right, .. } => limited(left) || limited(right),
                _ => false,
            }
        }
        !self.inline_stage(plan, outer) || !limited(plan)
    }

    /// Filter a nested query by an equality with its parent row and by other
    /// conditions, without comparing every parent with every child.
    fn keyed_filter(
        &mut self,
        input: &Plan,
        relation: &str,
        row: Binding,
        predicate: &Expr,
        outer: &Scope<'_>,
        scope: &Scope<'_>,
    ) -> Result<Option<String>> {
        let Some((parent, parents)) = &outer.parent else {
            return Ok(None);
        };
        let Some(Reference::Row(alias, schema)) = outer.refs.get(parent) else {
            return Ok(None);
        };
        // Only the outermost nested query runs once for every parent row.
        if outer.refs.len() != 1
            || !outer.guards.is_empty()
            || outer.collect_filter.is_some()
            || !matches!(input.node, Relation::Scan(_) | Relation::Named { .. })
        {
            return Ok(None);
        }
        let Some(keyed) = KeyedCondition::new(
            predicate,
            (row, &input.schema),
            (*parent, *schema),
            &Default::default(),
        ) else {
            return Ok(None);
        };
        let q = format!("santa_row_{}", row.0);
        let condition = self.keyed_match(&keyed, scope)?;
        let mut select = format!("SELECT {q}.* FROM {relation} AS {q} WHERE {condition}");
        let sides = [
            (relation.to_owned(), q.clone()),
            (parents.clone(), alias.clone()),
        ];
        let mut flat = scope.clone();
        flat.nested = false;
        let checks = self.keyed_checks(&keyed, &sides, &format!("{q}.*"), &flat)?;
        if !checks.is_empty() {
            let checks = self.materialize(checks.join(" UNION ALL "));
            select.push_str(&format!(" UNION ALL SELECT * FROM {checks}"));
        }
        Ok(Some(select))
    }

    /// Filter a nested query whose conditions are computed, without comparing
    /// every child with every enclosing row. A stage computes what depends on the
    /// child alone. Rows where that fails are kept apart and compared in order,
    /// so an error appears exactly when the original condition reaches it.
    fn split_filter(
        &mut self,
        input: &Plan,
        row: Binding,
        predicate: &Expr,
        outer: &Scope<'_>,
    ) -> Result<Option<String>> {
        if outer.refs.is_empty()
            || outer.collect_filter.is_some()
            || contains_collect(predicate)
            || !matches!(input.node, Relation::Scan(_) | Relation::Named { .. })
        {
            return Ok(None);
        }
        let (q, scope) = row_scope(outer, row, &input.schema);
        let rows = [(row, input.schema.as_slice())];
        let mut parts = Vec::new();
        add_operands(Binary::And, predicate, &mut parts);
        let plain = |part: &Expr| simple_filter(part, &rows, outer);
        let (own, others): (Vec<&Expr>, Vec<&Expr>) =
            parts.iter().partition(|part| refers_only_to(part, row));
        let own_fails = !own.iter().all(|part| plain(part));
        let mut operands = Vec::new();
        for part in others.iter().filter(|part| !plain(part)) {
            add_own_operands(
                part,
                row,
                &|value| total_operand(value, &|field| direct_field(field, &rows, outer)),
                &mut operands,
            );
        }
        if others.is_empty() || !own_fails && operands.is_empty() {
            return Ok(None);
        }
        let held = unused_name("santa_held", &input.schema);
        let mut ready = scope.clone();
        for (number, operand) in operands.iter().enumerate() {
            ready.computed.insert(
                std::ptr::from_ref(*operand),
                format!("struct_extract({q}.{held}, 'k{number}')"),
            );
        }
        let total = |part: &Expr| {
            total_condition(part, &|value| {
                operands.iter().any(|operand| std::ptr::eq(*operand, value))
                    || total_operand(value, &|field| direct_field(field, &rows, outer))
            })
        };
        if !others.iter().all(|part| total(part)) {
            return Ok(None);
        }

        // Only the child is in scope here, so lambdas may capture its columns.
        let (_, alone) = row_scope(&Scope::default(), row, &input.schema);
        let mut values = Vec::new();
        if !own.is_empty() {
            let own = self.chain(Binary::And, &own, &alone)?;
            values.push(format!("v := {own}"));
        }
        for (number, operand) in operands.iter().enumerate() {
            values.push(format!("k{number} := {}", self.expr(operand, &alone)?));
        }
        let source = self.relation(input, &Scope::default())?;
        let stage = self.materialize(format!(
            "SELECT {q}.*, {} AS {held} FROM {source} AS {q}",
            attempt(&values)
        ));

        // Rows that failed belong to the second branch alone.
        let mut conditions = vec![format!("{q}.{held} IS NOT NULL")];
        if !own.is_empty() {
            conditions.push(format!("struct_extract({q}.{held}, 'v')"));
        }
        for part in &others {
            conditions.push(self.scan_condition(part, &ready)?);
        }
        let columns = format!("{q}.* EXCLUDE ({held})");
        let source = outer.guarded_source(stage.clone());
        let failed = self.materialize(format!("SELECT * FROM {stage} WHERE {held} IS NULL"));
        let failed = outer.guarded_source(failed);
        let ordered = self.chain(Binary::And, &parts, &scope)?;
        Ok(Some(format!(
            "SELECT {columns} FROM {source} AS {q} WHERE {} \
             UNION ALL SELECT {columns} FROM {failed} AS {q} WHERE {ordered} IS TRUE",
            conditions.join(" AND ")
        )))
    }

    fn keyed_match(&mut self, keyed: &KeyedCondition<'_>, scope: &Scope<'_>) -> Result<String> {
        let mut parts = keyed
            .keys
            .iter()
            .map(|key| self.expr(key.condition, scope))
            .collect::<Result<Vec<_>>>()?;
        if keyed.fallible() {
            let all = self.chain(Binary::And, &keyed.parts, scope)?;
            parts.push(format!("({all}) IS TRUE"));
        } else {
            for part in &keyed.parts {
                if !keyed
                    .keys
                    .iter()
                    .any(|key| std::ptr::eq(key.condition, *part))
                {
                    parts.push(self.scan_condition(part, scope)?);
                }
            }
        }
        Ok(parts.join(" AND "))
    }

    /// Evaluate conditions in order and skip the rest once the result is known.
    /// Each appears twice. Unlike a subquery, CASE never runs a skipped branch.
    fn chain(&mut self, operator: Binary, parts: &[&Expr], scope: &Scope<'_>) -> Result<String> {
        let (skip, symbol) = if operator == Binary::And {
            ("FALSE", "AND")
        } else {
            ("TRUE", "OR")
        };
        let mut sql = String::new();
        for part in parts.iter().rev() {
            let value = format!("CAST({} AS BOOLEAN)", self.expr(part, scope)?);
            sql = if sql.is_empty() {
                value
            } else {
                format!("CASE WHEN {value} IS {skip} THEN {skip} ELSE {value} {symbol} {sql} END")
            };
        }
        Ok(format!("({sql})"))
    }

    /// A key that is null or comes after a condition that can fail leaves pairs
    /// outside the matches, yet evaluating them can still raise an error. These
    /// queries evaluate them and return no rows.
    fn keyed_checks(
        &mut self,
        keyed: &KeyedCondition<'_>,
        sides: &[(String, String); 2],
        columns: &str,
        scope: &Scope<'_>,
    ) -> Result<Vec<String>> {
        let source = |side: usize, filter: &str| {
            let (relation, alias) = &sides[side];
            let limit = if keyed.limited == Some(side) {
                " LIMIT 1"
            } else {
                ""
            };
            format!("(SELECT * FROM {relation} AS {alias}{filter}{limit}) AS {alias}")
        };
        let mut checks = Vec::new();
        if keyed.rest_fallible {
            let all = self.chain(Binary::And, &keyed.parts, scope)?;
            for side in 0..2 {
                let nulls = keyed
                    .keys
                    .iter()
                    .map(|key| {
                        Ok(format!(
                            "({}) IS NULL",
                            self.expr(key.operands[side], scope)?
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
                    .join(" OR ");
                let mut filters = [String::new(), String::new()];
                filters[side] = format!(" WHERE {nulls}");
                checks.push(format!(
                    "SELECT {columns} FROM {} JOIN {} ON ({all}) IS TRUE",
                    source(0, &filters[0]),
                    source(1, &filters[1])
                ));
            }
        }
        if let Some(side) = keyed.leading {
            let leading = self.chain(Binary::And, &keyed.parts[..keyed.first_key], scope)?;
            let other = self.expr(keyed.keys[0].operands[1 - side], scope)?;
            let first = |index: usize| {
                let (relation, alias) = &sides[index];
                let limit = if index == side { "" } else { " LIMIT 1" };
                format!("(SELECT * FROM {relation} AS {alias}{limit}) AS {alias}")
            };
            // No truth value is this long. Reading the other row keeps DuckDB
            // from testing the condition when that relation is empty.
            checks.push(format!(
                "SELECT {columns} FROM {} JOIN {} \
                 ON len(concat(CAST({leading} AS VARCHAR), left(CAST({other} AS VARCHAR), 0))) > 9",
                first(0),
                first(1)
            ));
        }
        Ok(checks)
    }

    fn condition(&mut self, expr: &Expr, scope: &Scope<'_>, inline: bool) -> Result<String> {
        if inline {
            // WHERE and ON already discard false and null.
            self.scan_condition(expr, scope)
        } else {
            let value = self.expr(expr, scope)?;
            Ok(format!("CAST(({value}) AS BOOLEAN) IS TRUE"))
        }
    }

    fn scan_condition(&mut self, expr: &Expr, scope: &Scope<'_>) -> Result<String> {
        // The caller has checked every operand. Native SQL preserves the truth
        // tables, and evaluating these operands out of order cannot hide an error.
        if let Expression::Binary(operator @ (Binary::And | Binary::Or), left, right) = &expr.node {
            let operator = if *operator == Binary::And {
                "AND"
            } else {
                "OR"
            };
            let left = self.scan_condition(left, scope)?;
            let right = self.scan_condition(right, scope)?;
            Ok(format!("(({left}) {operator} ({right}))"))
        } else if let Expression::Unary(Unary::Not, value) = &expr.node {
            Ok(format!("(NOT ({}))", self.scan_condition(value, scope)?))
        } else {
            self.expr(expr, scope)
        }
    }

    fn scan_value(
        &mut self,
        value: &str,
        ty: &Type,
        input: DecimalInput,
        path: &str,
        physical: Option<&DataType>,
    ) -> String {
        let total = input == DecimalInput::Declared
            || !contains_kind(ty, &Kind::Decimal)
            || physical.is_some_and(total_parquet_cast);
        if total && !physical.is_some_and(contains_narrow_float) {
            return cast(value, ty);
        }
        match &ty.kind {
            // Widen through the shortest spelling, so a stored 0.1 equals 0.1.
            Kind::Float if physical.is_some_and(contains_narrow_float) => {
                format!("CAST(CAST({value} AS VARCHAR) AS DOUBLE)")
            }
            Kind::Decimal => checked_decimal(value, input, path),
            Kind::List(element) => {
                let item = self.local();
                let element_type = match physical {
                    Some(
                        DataType::List(item)
                        | DataType::ListView(item)
                        | DataType::LargeList(item)
                        | DataType::LargeListView(item)
                        | DataType::FixedSizeList(item, _),
                    ) => Some(item.data_type()),
                    _ => None,
                };
                let mapped =
                    self.scan_value(&item, element, input, &format!("{path}[]"), element_type);
                format!("list_transform({value}, lambda {item}: {mapped})")
            }
            Kind::Object(fields) => {
                let fields = fields
                    .iter()
                    .map(|field| {
                        let access = format!("struct_extract({value}, {})", string(&field.name));
                        let path = format!("{path}.{}", field.name);
                        let field_type = match physical {
                            Some(DataType::Struct(fields)) => {
                                fields.find(&field.name).map(|(_, field)| field.data_type())
                            }
                            _ => None,
                        };
                        let item = self.scan_value(&access, &field.ty, input, &path, field_type);
                        format!("{} := {item}", ident(&field.name))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("CASE WHEN {value} IS NULL THEN NULL ELSE struct_pack({fields}) END")
            }
            _ => cast(value, ty),
        }
    }

    fn json_scan_value(
        &mut self,
        raw: &str,
        exact: &str,
        ty: &Type,
        integer_input: Option<IntegerInput>,
        path: &str,
    ) -> String {
        let value = format!("json_extract_string({exact}, '$')");
        let (expected, converted) = match &ty.kind {
            Kind::Null | Kind::Boolean if matches!(integer_input, Some(IntegerInput::Sampled)) => {
                let (kind, target) = if ty.kind == Kind::Null {
                    ("NULL", "VARCHAR")
                } else {
                    ("BOOLEAN", "BOOLEAN")
                };
                let message = string(&format!(
                    "{path}: value does not match sampled {kind}; use full inference or declare the field in a schema sidecar"
                ));
                return format!(
                    "CASE WHEN {raw} IS NULL OR json_type({raw}) = 'NULL' THEN NULL::{target}
                          WHEN json_type({raw}) = '{kind}' THEN CAST({raw} AS {target})
                          ELSE error({message}) END"
                );
            }
            Kind::Integer if let Some(input) = integer_input => {
                return checked_integer_text(&value, path, input);
            }
            Kind::Decimal => return checked_decimal(&value, DecimalInput::Text, path),
            Kind::List(element) => {
                let item = self.local();
                let array = format!("json_extract({raw}, '$[*]')");
                let (items, raw_item, exact_item) =
                    if json_needs_tokens(element, integer_input.is_some()) {
                        (
                            format!("list_zip({array}, json_extract({exact}, '$[*]'))"),
                            format!("{item}[1]"),
                            format!("{item}[2]"),
                        )
                    } else {
                        (array, item.clone(), item.clone())
                    };
                let mapped = self.json_scan_value(
                    &raw_item,
                    &exact_item,
                    element,
                    integer_input,
                    &format!("{path}[]"),
                );
                (
                    "ARRAY",
                    format!("list_transform({items}, lambda {item}: {mapped})"),
                )
            }
            Kind::Object(fields) if !fields.is_empty() => {
                // Check leaves individually so missing fields in an existing
                // object remain null, including siblings of exact numbers.
                let fields = fields
                    .iter()
                    .map(|field| {
                        let value = self.json_scan_value(
                            &json_child(raw, &field.name),
                            &json_child(exact, &field.name),
                            &field.ty,
                            integer_input,
                            &format!("{path}.{}", field.name),
                        );
                        format!("{} := {value}", ident(&field.name))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                ("OBJECT", format!("struct_pack({fields})"))
            }
            Kind::Timestamp(_) => {
                let text = format!("json_extract_string({raw}, '$')");
                let converted = checked_timestamp(&text, ty, path);
                let message = string(&format!("{path}: expected a JSON string for Timestamp"));
                return format!(
                    "CASE WHEN {raw} IS NULL OR json_type({raw}) = 'NULL' THEN NULL
                          WHEN json_type({raw}) = 'VARCHAR' THEN {converted}
                          ELSE error({message}) END"
                );
            }
            _ => {
                let structure = string(&serde_json::Value::String(data_type(ty)).to_string());
                return format!("json_transform_strict({raw}, {structure})");
            }
        };
        let message = string(&format!("{path}: expected JSON {expected}"));
        format!(
            "CASE WHEN {raw} IS NULL OR json_type({raw}) = 'NULL' THEN NULL
                  WHEN json_type({raw}) = '{expected}' THEN {converted} ELSE error({message}) END"
        )
    }

    fn order(
        &mut self,
        input: &Plan,
        row: Binding,
        keys: &[OrderKey],
        limit: Option<u64>,
        outer: &Scope<'_>,
    ) -> Result<String> {
        let relation = self.relation(input, outer)?;
        let (q, scope) = row_scope(outer, row, &input.schema);
        let suffix = self.order_suffix(&input.schema, keys, limit, &q, &scope)?;
        Ok(format!("SELECT {q}.* FROM {relation} AS {q}{suffix}"))
    }

    fn order_suffix(
        &mut self,
        schema: &[Field],
        keys: &[OrderKey],
        limit: Option<u64>,
        row: &str,
        scope: &Scope<'_>,
    ) -> Result<String> {
        let mut ordering = Vec::new();
        for key in keys {
            let direction = if key.descending { "DESC" } else { "ASC" };
            ordering.push(format!(
                "{} {direction} NULLS LAST",
                self.expr(&key.expr, scope)?
            ));
        }
        ordering.extend(
            schema
                .iter()
                .map(|field| format!("{row}.{} ASC NULLS LAST", ident(&field.name))),
        );
        let limit = limit.map_or_else(String::new, |count| format!(" LIMIT {count}"));
        Ok(format!(" ORDER BY {}{limit}", ordering.join(", ")))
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
            Aggregate::Avg if aggregate.ty.kind == Kind::Decimal => {
                let scale = numeric_scale(&aggregate.argument.as_ref().unwrap().ty);
                let units = integer_units(&argument, scale);
                self.decimal_ratio(
                    &format!("sum(CAST({units} AS BIGNUM))"),
                    &format!("count({argument})"),
                    9 - scale,
                    "average",
                )
            }
            Aggregate::Avg => format!("avg({argument})"),
            Aggregate::Min => format!("min({argument})"),
            Aggregate::Max => format!("max({argument})"),
            Aggregate::Collect => {
                let empty = cast("[]", &aggregate.ty);
                format!("coalesce(list({argument}), {empty})")
            }
        };
        Ok(format!(
            "{} AS {}",
            cast(&call, &aggregate.ty),
            ident(&aggregate.name)
        ))
    }

    fn expr(&mut self, expr: &Expr, scope: &Scope<'_>) -> Result<String> {
        if let Some(value) = scope.computed.get(&std::ptr::from_ref(expr)) {
            return Ok(value.clone());
        }
        Ok(match &expr.node {
            Expression::Literal(literal) => match literal {
                Literal::Null => "NULL".into(),
                Literal::Boolean(value) => value.to_string(),
                Literal::Integer(value) => cast(&string(&value.to_string()), &expr.ty),
                Literal::Decimal(value) | Literal::Float(value) => cast(&string(value), &expr.ty),
                Literal::String(value) => string(value),
            },
            Expression::Ref(binding) => match scope.refs.get(binding) {
                Some(Reference::Row(alias, fields)) => row_struct(alias, fields),
                Some(Reference::Value(value)) => value.clone(),
                None => return Err(Error(format!("unresolved plan binding {binding}"))),
            },
            Expression::Field(receiver, name) => {
                if let Expression::Ref(binding) = receiver.node
                    && let Some(Reference::Row(row, _)) = scope.refs.get(&binding)
                {
                    return Ok(format!("{row}.{}", ident(name)));
                }
                let receiver = self.expr(receiver, scope)?;
                format!("struct_extract({receiver}, {})", string(name))
            }
            Expression::Index(input, index) => {
                let list = self.expr(input, scope)?;
                // DuckDB list_extract is one-based. An index at i64::MAX
                // is already beyond every representable List.
                let position = index.saturating_add(1).min(i64::MAX as u64);
                format!("list_extract({list}, {position})")
            }
            Expression::Collect(plan) => {
                super::validate_plan(plan, &mut Default::default())?;
                if let Relation::Order {
                    input,
                    row,
                    keys,
                    limit,
                } = &plan.node
                {
                    // Ordering a derived relation does not order ARRAY's
                    // elements after DuckDB decorrelates the subquery.
                    let relation = self.ordered_collect_input(plan, input, scope)?;
                    let (alias, scope) = row_scope(scope, *row, &input.schema);
                    let record = row_struct(&alias, &input.schema);
                    let suffix = self.order_suffix(&input.schema, keys, *limit, &alias, &scope)?;
                    format!("ARRAY(SELECT {record} FROM {relation} AS {alias}{suffix})")
                } else {
                    let relation = self.relation(plan, scope)?;
                    let alias = self.local();
                    let record = row_struct(&alias, &plan.schema);
                    format!("ARRAY(SELECT {record} FROM {relation} AS {alias})")
                }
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
                    Unary::Minus if expr.ty.kind == Kind::Integer => {
                        self.checked_integer(&format!("(-CAST({value} AS HUGEINT))"))
                    }
                    Unary::Minus if expr.ty.kind == Kind::WideInteger => {
                        self.checked_wide_integer("0", &value, "-")
                    }
                    Unary::Minus => format!("(-({value}))"),
                    Unary::Not => format!("(NOT ({value}))"),
                    Unary::IsNull => format!("(({value}) IS NULL)"),
                    Unary::IsNotNull => format!("(({value}) IS NOT NULL)"),
                }
            }
            Expression::Binary(operator @ (Binary::And | Binary::Or), ..)
                if scope.nested && !contains_collect(expr) =>
            {
                let mut parts = Vec::new();
                add_operands(*operator, expr, &mut parts);
                self.chain(*operator, &parts, scope)?
            }
            Expression::Binary(operator, left, right) => {
                let logical = matches!(operator, Binary::And | Binary::Or);
                let subquery = logical && needs_subquery(right, scope);
                let left_sql = if subquery {
                    // The left operand moves into the subquery as well.
                    let mut scope = scope.clone();
                    scope.nested = true;
                    self.expr(left, &scope)?
                } else {
                    self.expr(left, scope)?
                };
                if logical {
                    let (skip, op) = if *operator == Binary::And {
                        ("FALSE", "AND")
                    } else {
                        ("TRUE", "OR")
                    };
                    let local = self.local();
                    let mut inner = scope.clone();
                    let value = if subquery {
                        inner.guards.push(format!("{local}.v IS NOT {skip}"));
                        format!("{local}.v")
                    } else {
                        local.clone()
                    };
                    let right_sql = self.expr(right, &inner)?;
                    let case = format!(
                        "CASE WHEN {value} IS {skip} THEN {skip} ELSE {value} {op} CAST({right_sql} AS BOOLEAN) END"
                    );
                    return Ok(if subquery {
                        format!(
                            "(SELECT {case} FROM (SELECT CAST({left_sql} AS BOOLEAN) AS v) AS {local})"
                        )
                    } else {
                        format!(
                            "(list_transform([CAST({left_sql} AS BOOLEAN)], lambda {local}: {case}))[1]"
                        )
                    });
                }
                let right_sql = self.expr(right, scope)?;
                let fallback = Type::new(Kind::Integer, true);
                let null_type = match operator {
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
                if *operator == Binary::Div
                    && right.ty.kind == Kind::Integer
                    && matches!(left.ty.kind, Kind::Integer | Kind::Decimal)
                {
                    let units = if left.ty.kind == Kind::Integer {
                        format!("CAST({left_sql} AS HUGEINT) * 1000000000")
                    } else {
                        format!("CAST({} AS HUGEINT)", integer_units(&left_sql, 9))
                    };
                    self.ratio_of_scaled_units(&units, &right_sql)
                } else if *operator == Binary::Div && expr.ty.kind == Kind::Decimal {
                    let left_scale = numeric_scale(&left.ty);
                    let right_scale = numeric_scale(&right.ty);
                    self.decimal_ratio(
                        &integer_units(&left_sql, left_scale),
                        &integer_units(&right_sql, right_scale),
                        9 + right_scale - left_scale,
                        "division",
                    )
                } else {
                    let (left_sql, right_sql) = if mixes_nanoseconds(&left.ty, &right.ty) {
                        (
                            self.nanoseconds(&left_sql, &left.ty),
                            self.nanoseconds(&right_sql, &right.ty),
                        )
                    } else {
                        (left_sql, right_sql)
                    };
                    let cheap_operands = |value: &Expr| {
                        matches!(value.node, Expression::Literal(_))
                            || direct_field(value, &[], scope)
                    };
                    self.binary(
                        *operator,
                        &left_sql,
                        &right_sql,
                        &expr.ty,
                        cheap_operands(left) && cheap_operands(right),
                    )
                }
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
                let (values, suffix) = if matches!(expr.node, Expression::Map { .. }) {
                    (value, "")
                } else {
                    (format!("[{value}]"), "[1]")
                };
                let mut scope = scope.clone();
                if needs_subquery(body, &scope) {
                    let base = self.local();
                    scope.guards.push(format!("{local}.item IS NOT NULL"));
                    scope
                        .refs
                        .insert(*item, Reference::Value(format!("{local}.item")));
                    let body = self.expr(body, &scope)?;
                    format!(
                        "(SELECT CASE WHEN {base}.v IS NULL THEN NULL ELSE ARRAY(
                        SELECT CASE WHEN {local}.item IS NULL THEN NULL ELSE {body} END
                        FROM unnest({base}.v) WITH ORDINALITY AS {local}(item, pos)
                        ORDER BY {local}.pos) END FROM (SELECT {values} AS v) AS {base}){suffix}"
                    )
                } else {
                    scope.refs.insert(*item, Reference::Value(local.clone()));
                    let body = self.expr(body, &scope)?;
                    format!(
                        "(list_transform({values}, lambda {local}: CASE WHEN {local} IS NULL THEN NULL ELSE {body} END)){suffix}"
                    )
                }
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
            Expression::Year(input) => {
                format!("year(CAST({} AS DATE))", self.expr(input, scope)?)
            }
            Expression::Convert(input) => {
                let value = self.expr(input, scope)?;
                match (&expr.ty.kind, &input.ty.kind) {
                    (Kind::Decimal, Kind::Float) => {
                        checked_decimal(&value, DecimalInput::Native, "decimal()")
                    }
                    (Kind::Decimal, Kind::String) => {
                        checked_decimal(&value, DecimalInput::Text, "decimal()")
                    }
                    (Kind::Boolean, Kind::String) => checked_boolean(&value, "boolean()"),
                    (Kind::Timestamp(_), Kind::String) => {
                        checked_timestamp(&value, &expr.ty, "timestamp()")
                    }
                    _ => cast(&value, &expr.ty),
                }
            }
        })
    }

    /// Count nanoseconds since 1970. Dates and coarser Timestamps reach far
    /// beyond the years 1677 to 2262 that a nanosecond Timestamp can hold.
    fn nanoseconds(&mut self, value: &str, ty: &Type) -> String {
        let local = self.local();
        let count = match ty.kind {
            Kind::Date => {
                format!("CAST({local} - DATE '1970-01-01' AS HUGEINT) * 86400000000000")
            }
            Kind::Timestamp(TimestampPrecision::Nanoseconds) => {
                format!("CAST(epoch_ns({local}) AS HUGEINT)")
            }
            _ => format!("CAST(epoch_us(CAST({local} AS TIMESTAMP)) AS HUGEINT) * 1000"),
        };
        let infinity = "1000000000000000000000000000000::HUGEINT";
        bind_value(
            &local,
            value,
            &format!(
                "CASE WHEN isfinite({local}) THEN {count} \
                 WHEN {local} > DATE '1970-01-01' THEN {infinity} \
                 WHEN {local} < DATE '1970-01-01' THEN -{infinity} END"
            ),
        )
    }

    fn ratio_of_scaled_units(&mut self, units: &str, right: &str) -> String {
        let ratio = self.local();
        let (n, d) = (format!("{ratio}.n"), format!("{ratio}.d"));
        // A scaled Integer and the units of any Decimal(38,9) fit HUGEINT.
        // For an i64 divisor twice the remainder fits, and rounding cannot
        // take the quotient beyond the numerator's magnitude.
        bind_value(
            &ratio,
            &format!("struct_pack(n := {units}, d := CAST({right} AS HUGEINT))"),
            &format!(
                "CASE WHEN {n} IS NULL OR {d} IS NULL THEN NULL
                      WHEN {d} = 0 THEN error('division by zero')
                      ELSE CAST(({n} // {d}) +
                           CASE WHEN 2 * abs({n} % {d}) >= abs({d})
                                THEN sign({n}) * sign({d}) ELSE 0 END AS DECIMAL(38,0))
                           * 0.000000001 END"
            ),
        )
    }

    fn decimal_ratio(
        &mut self,
        numerator: &str,
        denominator: &str,
        extra_digits: usize,
        operation: &str,
    ) -> String {
        let ratio = self.local();
        let divisor = self.local();
        let state = self.local();
        let digit = self.local();
        let candidate = self.local();
        let adjustment = self.local();
        let trial = self.local();
        let selected = self.local();
        let result = self.local();
        let rounded = self.local();
        let padded = self.local();
        let dividend = format!("ltrim({ratio}.n, '-')");
        let sign = format!(
            "CASE WHEN starts_with({ratio}.n, '-') <> starts_with({ratio}.d, '-') THEN '-' ELSE '' END"
        );
        let overflow = string(&format!("Overflow in Decimal {operation}"));

        // In long division, candidate q is possible when 10*r + digit >= q*d.
        // Split d at its last digit to compute ceil((q*d - digit)/10) without
        // overflowing unsigned 128 bits. After subtracting the threshold from
        // r, the resulting remainder also fits.
        let trials = format!(
            "list_transform(range(0, 10), lambda {candidate}: {})",
            bind_value(
                &adjustment,
                &format!(
                    "{candidate}::UHUGEINT * ({state}.divisor % 10::UHUGEINT)
                     + 9::UHUGEINT - {digit}.quotient::UHUGEINT"
                ),
                &format!(
                    "struct_pack(q := {candidate}, adjustment := {adjustment},
                                 threshold := {candidate}::UHUGEINT * ({state}.divisor // 10::UHUGEINT)
                                              + {adjustment} // 10::UHUGEINT)"
                ),
            ),
        );
        let step = bind_value(
            &selected,
            &format!(
                "list_last(list_filter({trials}, lambda {trial}: {trial}.threshold <= {state}.remainder))"
            ),
            &format!(
                "struct_pack(quotient := {state}.quotient || {selected}.q::VARCHAR,
                             remainder := ({state}.remainder - {selected}.threshold) * 10::UHUGEINT
                                          + (9::UHUGEINT - {selected}.adjustment % 10::UHUGEINT),
                             divisor := {state}.divisor)"
            ),
        );
        let divide = format!(
            "list_reduce(
                list_transform(string_split({dividend} || repeat('0', {extra_digits}), ''),
                    lambda {digit}: struct_pack(quotient := {digit}, remainder := 0::UHUGEINT, divisor := 0::UHUGEINT)),
                lambda {state}, {digit}: {step}, struct_pack(quotient := '', remainder := 0::UHUGEINT, divisor := {divisor}))"
        );
        // Round the unsigned result once with ties away from zero. The divisor
        // comes from a signed integer, so doubling the remainder fits UHUGEINT.
        let round = format!(
            "CAST(TRY(TRY_CAST({result}.quotient AS UHUGEINT) +
                CASE WHEN {result}.remainder * 2::UHUGEINT >= {divisor}
                     THEN 1::UHUGEINT ELSE 0::UHUGEINT END) AS VARCHAR)"
        );
        let decimal = bind_value(
            &padded,
            &format!("lpad({rounded}, greatest(length({rounded}), 10)::INTEGER, '0')"),
            &format!(
                "coalesce(TRY_CAST(({sign}) || left({padded}, -9) || '.' || right({padded}, 9)
                                  AS DECIMAL(38,9)), error({overflow}))"
            ),
        );
        let quotient = bind_value(
            &divisor,
            &format!("CAST(ltrim({ratio}.d, '-') AS UHUGEINT)"),
            &bind_value(&result, &divide, &bind_value(&rounded, &round, &decimal)),
        );
        bind_value(
            &ratio,
            &format!(
                "struct_pack(n := CAST({numerator} AS VARCHAR), d := CAST({denominator} AS VARCHAR))"
            ),
            &format!(
                "CASE WHEN {ratio}.n IS NULL OR {ratio}.d IS NULL THEN NULL
                      WHEN ltrim({ratio}.d, '0-') = '' THEN error('division by zero')
                      ELSE {quotient} END"
            ),
        )
    }

    fn binary(
        &mut self,
        operator: Binary,
        left: &str,
        right: &str,
        ty: &Type,
        cheap_operands: bool,
    ) -> String {
        use Binary::*;
        let symbol = match operator {
            And | Or => unreachable!("short-circuit expressions bind the right operand separately"),
            Div | Quotient | Remainder => {
                // Evaluate both operands once before applying the null and zero rules.
                let value = self.local();
                let (l, r) = (format!("{value}.l"), format!("{value}.r"));
                let division = match operator {
                    Div => format!("({l} / {r})"),
                    Quotient if ty.kind == Kind::WideInteger => format!(
                        "coalesce(TRY({l} // {r}), error('Overflow in WideInteger quotient'))"
                    ),
                    Quotient => format!(
                        "coalesce(TRY_CAST((CAST({l} AS HUGEINT) // CAST({r} AS HUGEINT)) AS BIGINT),
                                  error('Overflow in Integer quotient'))"
                    ),
                    Remainder if ty.kind == Kind::WideInteger => {
                        format!("CASE WHEN {r} = -1 THEN 0::HUGEINT ELSE {l} % {r} END")
                    }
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
        if matches!(operator, Add | Sub | Mul) && ty.kind == Kind::Integer {
            let wide = format!("(CAST({left} AS HUGEINT) {symbol} CAST({right} AS HUGEINT))");
            if cheap_operands {
                return integer_range_check(&wide);
            }
            return self.checked_integer(&wide);
        }
        if matches!(operator, Add | Sub | Mul) && ty.kind == Kind::WideInteger {
            return self.checked_wide_integer(left, right, symbol);
        }
        if operator == Mul && ty.kind == Kind::Decimal {
            return self.decimal_product(left, right);
        }
        let sql = format!("(({left}) {symbol} ({right}))");
        if matches!(operator, Add | Sub | Mul) && ty.kind == Kind::Decimal {
            cast(&sql, ty)
        } else {
            sql
        }
    }

    fn checked_integer(&mut self, wide: &str) -> String {
        let local = self.local();
        bind_value(&local, wide, &integer_range_check(&local))
    }

    fn checked_wide_integer(&mut self, left: &str, right: &str, operator: &str) -> String {
        let pair = self.local();
        format!(
            "(list_transform([struct_pack(l := CAST({left} AS HUGEINT), r := CAST({right} AS HUGEINT))], lambda {pair}: \
             CASE WHEN {pair}.l IS NULL OR {pair}.r IS NULL THEN NULL \
             ELSE coalesce(TRY({pair}.l {operator} {pair}.r), error('Overflow in WideInteger arithmetic')) END))[1]"
        )
    }

    fn decimal_product(&mut self, left: &str, right: &str) -> String {
        let pair = self.local();
        let (l, r) = (format!("{pair}.l"), format!("{pair}.r"));
        let fallback = self.rescaled_decimal_product(&l, &r);
        format!(
            "(list_transform([struct_pack(l := CAST({left} AS DECIMAL(38,9)), r := CAST({right} AS DECIMAL(38,9)))], lambda {pair}: \
             CASE WHEN {l} IS NULL OR {r} IS NULL THEN NULL \
             ELSE coalesce(TRY_CAST(TRY({l} * {r}) AS DECIMAL(38,9)), {fallback}) END))[1]"
        )
    }

    fn rescaled_decimal_product(&mut self, left: &str, right: &str) -> String {
        let parts = self.local();
        let product = self.local();
        let scale = 1_000_000_000;
        let lhs = format!("abs({parts}.l)");
        let rhs = format!("abs({parts}.r)");
        let (lw, rw) = (format!("({lhs} // {scale})"), format!("({rhs} // {scale})"));
        let (lf, rf) = (format!("({lhs} % {scale})"), format!("({rhs} % {scale})"));
        // Multiply whole and fractional parts separately. Drop the extra
        // scale only after the fractional product has been rounded once.
        let scaled = format!(
            "{lw} * {rw} * {scale} + {lw} * {rf} + {rw} * {lf} + (({lf} * {rf} + 500000000) // {scale})"
        );
        let text = format!("CAST({product} AS VARCHAR)");
        let padded = format!("lpad({text}, greatest(length({text}), 10)::INTEGER, '0')");
        let sign = format!("CASE WHEN ({parts}.l < 0) <> ({parts}.r < 0) THEN '-' ELSE '' END");
        format!(
            "(list_transform([struct_pack(\
                l := CAST(replace(CAST({left} AS VARCHAR), '.', '') AS HUGEINT), \
                r := CAST(replace(CAST({right} AS VARCHAR), '.', '') AS HUGEINT))], lambda {parts}: \
              (list_transform([TRY({scaled})], lambda {product}: \
                CASE WHEN {product} IS NULL OR {product} > 99999999999999999999999999999999999999::HUGEINT \
                THEN error('Overflow in Decimal multiplication') \
                ELSE CAST(({sign}) || left({padded}, -9) || '.' || right({padded}, 9) AS DECIMAL(38,9)) END))[1]))[1]"
        )
    }
}

fn mixes_nanoseconds(left: &Type, right: &Type) -> bool {
    let nanoseconds = Kind::Timestamp(TimestampPrecision::Nanoseconds);
    let other =
        |ty: &Type| ty.kind != nanoseconds && matches!(ty.kind, Kind::Date | Kind::Timestamp(_));
    left.kind == nanoseconds && other(right) || right.kind == nanoseconds && other(left)
}

fn bind_value(name: &str, value: &str, body: &str) -> String {
    format!("(list_transform([{value}], lambda {name}: {body}))[1]")
}

fn integer_range_check(wide: &str) -> String {
    // A narrowing cast alone lets DuckDB rewrite a comparison and skip overflow.
    // Keep the explicit check around the widened arithmetic result.
    format!(
        "CASE WHEN {wide} NOT BETWEEN {} AND {} THEN error('Overflow in Integer arithmetic')
              ELSE CAST({wide} AS BIGINT) END",
        i64::MIN,
        i64::MAX,
    )
}

fn numeric_scale(ty: &Type) -> usize {
    if ty.kind == Kind::Decimal { 9 } else { 0 }
}

fn integer_units(value: &str, scale: usize) -> String {
    let text = format!("CAST({value} AS VARCHAR)");
    if scale == 0 {
        text
    } else {
        format!("replace({text}, '.', '')")
    }
}

fn json_child(value: &str, field: &str) -> String {
    format!("json_extract({value}, {})", json_pointer(field))
}

fn json_pointer(field: &str) -> String {
    string(&format!("/{}", field.replace('~', "~0").replace('/', "~1")))
}

fn contains_kind(ty: &Type, target: &Kind) -> bool {
    match &ty.kind {
        Kind::List(element) => contains_kind(element, target),
        Kind::Object(fields) => fields.iter().any(|field| contains_kind(&field.ty, target)),
        kind => kind == target,
    }
}

fn collect_equality_keys<'a>(
    expr: &'a Expr,
    child: Binding,
    parent: Binding,
    keys: &mut Vec<(&'a str, &'a str)>,
) {
    let Expression::Binary(operator, left, right) = &expr.node else {
        return;
    };
    match operator {
        Binary::And => {
            collect_equality_keys(left, child, parent, keys);
            collect_equality_keys(right, child, parent, keys);
        }
        Binary::Eq if left.ty.kind == right.ty.kind => {
            if let (Some((left_row, left_field, _)), Some((right_row, right_field, _))) =
                (row_field(left), row_field(right))
            {
                if (left_row, right_row) == (child, parent) {
                    keys.push((left_field, right_field));
                } else if (left_row, right_row) == (parent, child) {
                    keys.push((right_field, left_field));
                }
            }
        }
        _ => {}
    }
}

fn row_field(value: &Expr) -> Option<(Binding, &str, &Type)> {
    let Expression::Field(input, field) = &value.node else {
        return None;
    };
    let Expression::Ref(binding) = input.node else {
        return None;
    };
    Some((binding, field, &input.ty))
}

fn direct_field(value: &Expr, rows: &[(Binding, &[Field])], outer: &Scope<'_>) -> bool {
    let Some((id, name, receiver)) = row_field(value) else {
        return false;
    };
    let schema = rows
        .iter()
        .find(|(row, _)| *row == id)
        .map(|(_, schema)| *schema)
        .or_else(|| match outer.refs.get(&id) {
            Some(Reference::Row(_, schema)) => Some(*schema),
            Some(Reference::Value(_)) => match &receiver.kind {
                Kind::Object(fields) => Some(fields.as_slice()),
                _ => None,
            },
            None => None,
        });
    schema.is_some_and(|fields| {
        fields
            .iter()
            .any(|field| field.name == name && field.ty.kind == value.ty.kind)
    })
}

/// A single equality evaluates both operands for every pair of rows, so there is
/// no short-circuit order to preserve. Skipped branches add guards, and then a
/// hash join could evaluate a key for a row that the guard excludes.
fn lone_equality(expr: &Expr, outer: &Scope<'_>) -> bool {
    matches!(&expr.node, Expression::Binary(Binary::Eq, left, right)
        if left.ty.kind != Kind::Null
            && right.ty.kind != Kind::Null
            && !contains_collect(left)
            && !contains_collect(right))
        && outer.guards.is_empty()
}

/// A conjunction that includes an equality between two rows. DuckDB can hash the
/// equality, and the other conditions then run on the matching pairs.
struct KeyedCondition<'a> {
    parts: Vec<&'a Expr>,
    keys: Vec<Key<'a>>,
    first_key: usize,
    /// A condition after the first key can raise an error.
    rest_fallible: bool,
    /// The one row used by conditions before the key, if they can raise an error.
    leading: Option<usize>,
    /// The side where one row stands for all rows when looking for errors.
    limited: Option<usize>,
}

struct Key<'a> {
    condition: &'a Expr,
    operands: [&'a Expr; 2],
}

impl<'a> KeyedCondition<'a> {
    /// Treat the `held` operands of each side as values that cannot fail.
    fn new(
        on: &'a Expr,
        left: (Binding, &[Field]),
        right: (Binding, &[Field]),
        held: &[Vec<&Expr>; 2],
    ) -> Option<Self> {
        if contains_collect(on) {
            return None;
        }
        let rows = [left, right];
        let total = |expr: &Expr| {
            total_condition(expr, &|value| {
                held.iter().flatten().any(|held| std::ptr::eq(*held, value))
                    || total_operand(value, &|path| local_path(path, &rows))
            })
        };
        let bindings = [left.0, right.0];
        let mut parts = Vec::new();
        add_operands(Binary::And, on, &mut parts);
        let key = |part: &'a Expr| {
            let Expression::Binary(Binary::Eq, l, r) = &part.node else {
                return None;
            };
            let uses = |expr: &Expr| bindings.map(|row| refers_to(expr, row));
            let operands = match (uses(l), uses(r)) {
                ([true, false], [false, true]) => [l.as_ref(), r.as_ref()],
                ([false, true], [true, false]) => [r.as_ref(), l.as_ref()],
                _ => return None,
            };
            total(part).then_some(Key {
                condition: part,
                operands,
            })
        };
        let first_key = parts.iter().position(|part| key(part).is_some())?;
        let (before, after) = parts.split_at(first_key);
        // A key after a condition that can fail must not hide that failure.
        let keys: Vec<_> = after
            .iter()
            .take_while(|part| total(part))
            .filter_map(|part| key(part))
            .collect();
        let used = |parts: &[&Expr], side: usize| {
            parts.iter().any(|part| {
                !keys.iter().any(|key| std::ptr::eq(key.condition, *part))
                    && refers_to(part, bindings[side])
            })
        };
        let leading = if before.iter().all(|part| total(part)) {
            None
        } else if !used(before, 1) {
            Some(0)
        } else if !used(before, 0) {
            Some(1)
        } else {
            return None;
        };
        let limited = if keys.len() > 1 {
            None
        } else if !used(&parts, 1) {
            Some(1)
        } else if !used(&parts, 0) {
            Some(0)
        } else {
            None
        };
        Some(Self {
            first_key,
            rest_fallible: !after.iter().all(|part| total(part)),
            leading,
            limited,
            keys,
            parts,
        })
    }

    fn fallible(&self) -> bool {
        self.rest_fallible || self.leading.is_some()
    }

    /// DuckDB hashes a left join whose other conditions compare the two rows or
    /// test only the right one.
    fn splits_left_join(&self, left: Binding, right: Binding) -> bool {
        self.parts.iter().any(|part| {
            let compares = match &part.node {
                Expression::Binary(operator, l, r) => {
                    !matches!(operator, Binary::And | Binary::Or)
                        && refers_to(l, right) != refers_to(r, right)
                        && !matches!(l.node, Expression::Literal(_))
                        && !matches!(r.node, Expression::Literal(_))
                }
                _ => false,
            };
            !compares && (refers_to(part, left) || !refers_to(part, right))
        })
    }
}

/// Split a chain of one Boolean operator into its operands, left to right.
fn add_operands<'a>(operator: Binary, expr: &'a Expr, parts: &mut Vec<&'a Expr>) {
    match &expr.node {
        Expression::Binary(found, left, right) if *found == operator => {
            add_operands(operator, left, parts);
            add_operands(operator, right, parts);
        }
        _ => parts.push(expr),
    }
}

fn refers_to(expr: &Expr, row: Binding) -> bool {
    use Expression::*;
    match &expr.node {
        Ref(binding) => *binding == row,
        Literal(_) => false,
        // Assume the most about a nested query.
        Collect(_) => true,
        Field(e, _) | Index(e, _) | Unary(_, e) | Flatten(e) | Length(e) | Year(e) | Convert(e) => {
            refers_to(e, row)
        }
        Binary(_, l, r) => refers_to(l, row) || refers_to(r, row),
        Object(fields) => fields.iter().any(|field| refers_to(&field.expr, row)),
        List(items) => items.iter().any(|item| refers_to(item, row)),
        Map { input, body, .. } | Construct { input, body, .. } => {
            refers_to(input, row) || refers_to(body, row)
        }
    }
}

/// Whether an expression uses no row other than this one.
fn refers_only_to(expr: &Expr, row: Binding) -> bool {
    fn check(expr: &Expr, allowed: &mut Vec<Binding>) -> bool {
        use Expression::*;
        match &expr.node {
            Ref(binding) => allowed.contains(binding),
            Literal(_) => true,
            Collect(_) => false,
            Field(e, _)
            | Index(e, _)
            | Unary(_, e)
            | Flatten(e)
            | Length(e)
            | Year(e)
            | Convert(e) => check(e, allowed),
            Binary(_, l, r) => check(l, allowed) && check(r, allowed),
            Object(fields) => fields.iter().all(|field| check(&field.expr, allowed)),
            List(items) => items.iter().all(|item| check(item, allowed)),
            Map { input, item, body } | Construct { input, item, body } => {
                let input = check(input, allowed);
                allowed.push(*item);
                let body = check(body, allowed);
                allowed.pop();
                input && body
            }
        }
    }
    check(expr, &mut vec![row])
}

/// Operands that can fail in equalities between the two rows of a join, by side.
fn computed_keys<'a>(on: &'a Expr, rows: &[(Binding, &[Field]); 2]) -> [Vec<&'a Expr>; 2] {
    let mut operands: [Vec<&Expr>; 2] = Default::default();
    let mut parts = Vec::new();
    add_operands(Binary::And, on, &mut parts);
    for part in parts {
        let Expression::Binary(Binary::Eq, left, right) = &part.node else {
            continue;
        };
        let side = |expr: &Expr| {
            (0..2).find(|side| {
                let row = rows[*side].0;
                refers_to(expr, row) && refers_only_to(expr, row)
            })
        };
        if let (Some(l), Some(r)) = (side(left), side(right))
            && l != r
        {
            for (side, operand) in [(l, left), (r, right)] {
                if !total_operand(operand, &|path| local_path(path, rows)) {
                    operands[side].push(operand);
                }
            }
        }
    }
    operands
}

/// Find the operands of comparisons that use only this row and can fail.
fn add_own_operands<'a>(
    expr: &'a Expr,
    row: Binding,
    total: &dyn Fn(&Expr) -> bool,
    operands: &mut Vec<&'a Expr>,
) {
    match &expr.node {
        Expression::Binary(operator, left, right) => {
            for side in [left, right] {
                if matches!(operator, Binary::And | Binary::Or) {
                    add_own_operands(side, row, total, operands);
                } else if refers_to(side, row) && refers_only_to(side, row) && !total(side) {
                    operands.push(side);
                }
            }
        }
        Expression::Unary(Unary::Not, value) => add_own_operands(value, row, total, operands),
        _ if refers_to(expr, row) && refers_only_to(expr, row) && !total(expr) => {
            operands.push(expr);
        }
        _ => {}
    }
}

/// A struct of these values, or null if computing any of them fails. DuckDB
/// rejects error() directly inside TRY but accepts it inside a lambda.
fn attempt(values: &[String]) -> String {
    format!(
        "list_extract(TRY(list_transform([true], lambda santa_try: struct_pack({}))), 1)",
        values.join(", ")
    )
}

fn unused_name(base: &str, fields: &[Field]) -> String {
    let mut name = String::from(base);
    while fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case(&name))
    {
        name.push('_');
    }
    name
}

fn used_names(plan: &Plan) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    add_schema(&plan.schema, &mut names);
    add_plan(plan, &mut names);
    names
}

fn add_schema(fields: &[Field], names: &mut BTreeSet<String>) {
    for field in fields {
        names.insert(field.name.clone());
        add_type(&field.ty, names);
    }
}

fn add_type(ty: &Type, names: &mut BTreeSet<String>) {
    match &ty.kind {
        Kind::Object(fields) => add_schema(fields, names),
        Kind::List(element) => add_type(element, names),
        _ => {}
    }
}

fn add_plan(plan: &Plan, names: &mut BTreeSet<String>) {
    match &plan.node {
        Relation::Scan(_) => {}
        Relation::Named { input, .. } => add_plan(input, names),
        Relation::Filter {
            input, predicate, ..
        } => {
            add_plan(input, names);
            add_expr(predicate, names);
        }
        Relation::Project { input, fields, .. } => {
            add_plan(input, names);
            fields.iter().for_each(|field| add_expr(&field.expr, names));
        }
        Relation::Join {
            left, right, on, ..
        } => {
            add_plan(left, names);
            add_plan(right, names);
            add_expr(on, names);
        }
        Relation::Expand { input, list, .. } => {
            add_plan(input, names);
            add_expr(list, names);
        }
        Relation::Aggregate {
            input,
            keys,
            aggregates,
            ..
        } => {
            add_plan(input, names);
            keys.iter().for_each(|key| add_expr(&key.expr, names));
            for argument in aggregates.iter().filter_map(|item| item.argument.as_ref()) {
                add_expr(argument, names);
            }
        }
        // These depend on whole rows: Distinct compares them, and a limited
        // Order breaks ties with them.
        Relation::Distinct(input) => {
            add_schema(&input.schema, names);
            add_plan(input, names);
        }
        Relation::Order {
            input, keys, limit, ..
        } => {
            if limit.is_some() {
                add_schema(&input.schema, names);
            }
            add_plan(input, names);
            keys.iter().for_each(|key| add_expr(&key.expr, names));
        }
        Relation::Limit { input, .. } => add_plan(input, names),
    }
}

fn add_expr(expr: &Expr, names: &mut BTreeSet<String>) {
    use Expression::*;
    match &expr.node {
        Literal(_) => {}
        // A whole record escapes unless a field is taken from it.
        Ref(_) => add_type(&expr.ty, names),
        Field(input, name) => {
            names.insert(name.clone());
            if !matches!(input.node, Ref(_)) {
                add_expr(input, names);
            }
        }
        Collect(plan) => {
            add_schema(&plan.schema, names);
            add_plan(plan, names);
        }
        Index(input, _)
        | Unary(_, input)
        | Flatten(input)
        | Length(input)
        | Year(input)
        | Convert(input) => add_expr(input, names),
        Binary(_, left, right) => {
            add_expr(left, names);
            add_expr(right, names);
        }
        Object(fields) => fields.iter().for_each(|field| add_expr(&field.expr, names)),
        List(items) => items.iter().for_each(|item| add_expr(item, names)),
        Map { input, body, .. } | Construct { input, body, .. } => {
            add_expr(input, names);
            add_expr(body, names);
        }
    }
}

/// Accept a field of a local row, or a field reached through its Objects.
/// Extraction from a null Object yields null and cannot fail.
fn local_path(value: &Expr, rows: &[(Binding, &[Field])]) -> bool {
    if let Expression::Field(input, name) = &value.node
        && matches!(input.node, Expression::Field(..))
    {
        return matches!(&input.ty.kind, Kind::Object(fields)
            if fields.iter().any(|field| field.name == *name && field.ty.kind == value.ty.kind))
            && local_path(input, rows);
    }
    direct_field(value, rows, &Scope::default())
}

fn simple_filter(expr: &Expr, rows: &[(Binding, &[Field])], outer: &Scope<'_>) -> bool {
    total_condition(expr, &|value| {
        total_operand(value, &|field| direct_field(field, rows, outer))
    })
}

fn total_operand(value: &Expr, field: &dyn Fn(&Expr) -> bool) -> bool {
    if !value.ty.ordered_scalar() && value.ty.kind != Kind::Boolean {
        return false;
    }
    match &value.node {
        Expression::Literal(Literal::Decimal(text)) => {
            value.ty.kind == Kind::Decimal && !text.contains(['e', 'E']) && decimal_text_fits(text)
        }
        Expression::Literal(literal) => literal.ty().kind == value.ty.kind,
        _ => total_value(value, field),
    }
}

/// Accept functions that return a value or null for every input.
fn total_value(value: &Expr, field: &dyn Fn(&Expr) -> bool) -> bool {
    match &value.node {
        Expression::Literal(Literal::String(_)) => true,
        Expression::Length(input) | Expression::Year(input) | Expression::Index(input, _) => {
            total_value(input, field)
        }
        Expression::Convert(input) if input.ty.kind == value.ty.kind => total_value(input, field),
        Expression::Binary(Binary::Add, left, right) => [left, right]
            .iter()
            .all(|operand| operand.ty.kind == Kind::String && total_value(operand, field)),
        _ => field(value),
    }
}

fn total_condition(expr: &Expr, operand: &dyn Fn(&Expr) -> bool) -> bool {
    match &expr.node {
        Expression::Binary(Binary::And | Binary::Or, left, right) => {
            total_condition(left, operand) && total_condition(right, operand)
        }
        Expression::Binary(
            Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge,
            left,
            right,
        ) => {
            // Widening a WideInteger to Decimal can overflow.
            let kinds = (&left.ty.kind, &right.ty.kind);
            (left.ty.kind == right.ty.kind || left.ty.numeric() && right.ty.numeric())
                && !matches!(
                    kinds,
                    (Kind::WideInteger, Kind::Decimal) | (Kind::Decimal, Kind::WideInteger)
                )
                && operand(left)
                && operand(right)
        }
        Expression::Unary(Unary::IsNull | Unary::IsNotNull, value) => operand(value),
        Expression::Unary(Unary::Not, value) => {
            value.ty.kind == Kind::Boolean && total_condition(value, operand)
        }
        _ => expr.ty.kind == Kind::Boolean && operand(expr),
    }
}

/// DuckDB drops a UTC offset when it casts text to TIMESTAMP, but applies it for
/// TIMESTAMP_NS. Reject offsets other than zero so neither changes the instant.
/// Accept true, t, yes, y, and 1, and their opposites, in any capitalization.
fn checked_boolean(value: &str, path: &str) -> String {
    let message = string(&format!(
        "{path}: expected true or false, yes or no, t or f, y or n, or 1 or 0, found "
    ));
    format!(
        "CASE WHEN {value} IS NULL THEN NULL ELSE coalesce(TRY_CAST(trim({value}) AS BOOLEAN), error({message} || to_json({value})::VARCHAR)) END"
    )
}

fn checked_timestamp(value: &str, ty: &Type, path: &str) -> String {
    let offset =
        string(r":[0-9]{1,2}(?:\.[0-9]*)?[[:space:]]*[+-][0-9:]*[1-9][0-9:]*[[:space:]]*$");
    let message = string(&format!(
        "{path}: a Timestamp has no time zone, so its UTC offset would be lost; use TimestampTZ or timestamp_tz(...)"
    ));
    format!(
        "CASE WHEN regexp_matches({value}, {offset}) THEN error({message}) ELSE {} END",
        cast(value, ty)
    )
}

fn checked_decimal(value: &str, input: DecimalInput, path: &str) -> String {
    // Parsing a floating point value's shortest round-tripping spelling avoids
    // extra rounding in DuckDB's direct float-to-Decimal conversion.
    let text = format!("trim(CAST({value} AS VARCHAR))");
    let decimal = format!("TRY_CAST({text} AS DECIMAL(38,9))");
    let exact = match input {
        DecimalInput::Csv | DecimalInput::Text => text_fits_scale(&text, 9),
        _ => format!("TRY(cast_to_type({decimal}, {value})) = {value}"),
    };
    let hint = if input == DecimalInput::Csv {
        ". Declare this column as String in its schema sidecar for exact identifiers, or as Float if approximation is intended"
    } else {
        ""
    };
    let message = string(&format!(
        "{path}: value cannot be represented without loss as Decimal(38,9){hint}"
    ));
    let ordinary = if input != DecimalInput::Native {
        // An ordinary fixed-point token with at most nine fractional digits
        // needs only the range check from the cast. DuckDB parses 18 digits
        // in 64-bit arithmetic, several times faster than 38, so use the wide
        // cast only for values outside that range.
        let pattern = string(r"^[+-]?(?:[0-9]+(?:\.[0-9]{0,9})?|\.[0-9]{1,9})$");
        format!(
            "WHEN regexp_full_match({text}, {pattern}) THEN coalesce(CAST(TRY_CAST({text} AS DECIMAL(18,9)) AS DECIMAL(38,9)), {decimal}, error({message})) "
        )
    } else {
        String::new()
    };
    format!(
        "CASE WHEN {value} IS NULL THEN NULL {ordinary}WHEN {decimal} IS NOT NULL AND {exact} THEN {decimal} ELSE error({message}) END"
    )
}

fn checked_integer_text(value: &str, path: &str, input: IntegerInput) -> String {
    let text = format!("trim({value})");
    let exact = text_fits_scale(&text, 0);
    let message = integer_input_error(path, input);
    format!(
        "CASE WHEN {value} IS NULL THEN NULL
              WHEN regexp_full_match({text}, '[+-]?[0-9]+')
                THEN coalesce(TRY_CAST({text} AS BIGINT), error({message}))
              WHEN {exact} THEN coalesce(TRY_CAST(TRY_CAST({text} AS DECIMAL(38,9)) AS BIGINT), error({message}))
              ELSE error({message}) END"
    )
}

fn json_top_integer(raw: &str, pointer: &str, path: &str, input: IntegerInput) -> String {
    let value = format!("json_extract_string({raw}, {pointer})");
    // Ask for the token type at the original path. DuckDB's signed and
    // unsigned JSON integer tokens keep all their digits. Only a Double token
    // needs the original spelling recovered before the exactness check.
    let kind = format!("json_type({raw}, {pointer})");
    let message = integer_input_error(path, input);
    let exact = format!("json_extract_string({}, {pointer})", json_exact(raw));
    format!(
        "CASE WHEN {kind} IN ('BIGINT', 'UBIGINT') THEN coalesce(TRY_CAST({value} AS BIGINT), error({message}))
              WHEN {kind} = 'DOUBLE' THEN {}
              ELSE {} END",
        checked_integer_text(&exact, path, input),
        checked_integer_text(&value, path, input),
    )
}

fn integer_input_error(path: &str, input: IntegerInput) -> String {
    let hint = match input {
        IntegerInput::Sampled => "use full inference or declare the field in a schema sidecar",
        IntegerInput::Declared => "choose a type that preserves the value in its schema sidecar",
    };
    string(&format!(
        "{path}: value cannot be represented without loss as Integer; {hint}"
    ))
}

fn text_fits_scale(text: &str, scale: usize) -> String {
    // After removing trailing zeros, the exponent must bring the last
    // significant digit within the supported fractional places.
    let pattern = string(r"^[+-]?([0-9]*)(?:\.([0-9]*))?(?:[eE]([+-]?[0-9]+))?$");
    let whole = format!("regexp_extract({text}, {pattern}, 1)");
    let fraction = format!("regexp_extract({text}, {pattern}, 2)");
    let digits = format!("rtrim({whole} || {fraction}, '0')");
    let exponent = format!("regexp_extract({text}, {pattern}, 3)");
    let exponent = format!("TRY_CAST(COALESCE(NULLIF({exponent}, ''), '0') AS BIGINT)::HUGEINT");
    format!(
        "regexp_full_match({text}, {pattern}) AND ({digits} = '' OR length({digits}) - length({whole}) - {exponent} <= {scale})"
    )
}
