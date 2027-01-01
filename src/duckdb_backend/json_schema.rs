use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

use serde::de::{Deserializer as _, Error as _, SeqAccess, Visitor};
use serde_json::Value;

use super::{IntegerInput, decimal_text_fits, io_error};
use crate::{
    Error, Result, error,
    plan::{Field, Kind, Schema, TimestampPrecision, Type},
};

pub(super) fn read_sidecar(sidecar: &Path) -> Result<Option<Schema>> {
    if !sidecar.is_file() {
        return Ok(None);
    }
    let input = File::open(sidecar).map_err(io_error(sidecar))?;
    let declaration = serde_json::from_reader(input)
        .map_err(|error| Error(format!("{}: {error}", sidecar.display())))?;
    declared(declaration)
        .and_then(object)
        .map(Some)
        .map_err(|error| Error(format!("{}: {error}", sidecar.display())))
}

pub(super) fn read(
    path: &Path,
    sample: Option<usize>,
) -> Result<(Schema, Option<IntegerInput>, &'static str)> {
    let mut input = BufReader::new(File::open(path).map_err(io_error(path))?);
    let has_bom = input
        .fill_buf()
        .map_err(io_error(path))?
        .starts_with(b"\xef\xbb\xbf");
    if has_bom {
        input.consume(3);
    }
    let sidecar = path.with_extension("schema.json");
    let array = starts_with_array(&mut input).map_err(io_error(path))?;
    // In auto mode DuckDB can identify a BOM-prefixed array as one record.
    let format = if has_bom && array { "array" } else { "auto" };
    if let Some(schema) = read_sidecar(&sidecar)? {
        return Ok((schema, Some(IntegerInput::Declared), format));
    }
    let mut schema = Type::object(Vec::new(), false);
    let source_error = |error: serde_json::Error| Error(format!("{}: {error}", path.display()));
    if array {
        let mut complete = false;
        let mut parser = serde_json::Deserializer::from_reader(input);
        let result = parser.deserialize_seq(ArrayRows {
            schema: &mut schema,
            limit: sample,
            complete: &mut complete,
        });
        if !complete {
            result.map_err(source_error)?;
            parser.end().map_err(source_error)?;
        }
    } else {
        let stream = serde_json::Deserializer::from_reader(input).into_iter::<Value>();
        let mut remaining = sample.unwrap_or(usize::MAX);
        for value in stream.take(remaining) {
            let records = match value.map_err(source_error)? {
                Value::Array(records) => records,
                value => vec![value],
            };
            for record in records.into_iter().take(remaining) {
                add_record(&mut schema, record)
                    .map_err(|error| Error(format!("{}: {error}", path.display())))?;
                remaining -= 1;
            }
            if remaining == 0 {
                break;
            }
        }
    }
    let fields = object(schema)?;
    if fields.is_empty() {
        return error(format!(
            "{}: cannot infer row fields; add {}",
            path.display(),
            sidecar.display()
        ));
    }
    Ok((fields, sample.map(|_| IntegerInput::Sampled), format))
}

fn starts_with_array(input: &mut impl BufRead) -> std::io::Result<bool> {
    loop {
        let buffer = input.fill_buf()?;
        if let Some(byte) = buffer.iter().find(|byte| !byte.is_ascii_whitespace()) {
            return Ok(*byte == b'[');
        }
        if buffer.is_empty() {
            return Ok(false);
        }
        let consumed = buffer.len();
        input.consume(consumed);
    }
}

fn add_record(schema: &mut Type, record: Value) -> Result<()> {
    if !record.is_object() {
        return error("a relation requires JSON objects as rows");
    }
    if fits(schema, &record) {
        return Ok(());
    }
    let record = inferred(record)?;
    let previous = std::mem::replace(schema, Type::new(Kind::Null, true));
    *schema = merge(previous, record)?;
    Ok(())
}

/// Whether merging the type of a value would leave this type unchanged. Most
/// records repeat the types of earlier ones.
fn fits(ty: &Type, value: &Value) -> bool {
    match (&ty.kind, value) {
        (_, Value::Null) => ty.nullable,
        (Kind::Boolean, Value::Bool(_)) | (Kind::String, Value::String(_)) => true,
        (Kind::Integer, Value::Number(number)) => number.is_i64(),
        (Kind::Decimal, Value::Number(number)) => {
            let text = number.as_str();
            text.len() <= 20 && !text.contains(['e', 'E']) && decimal_text_fits(text)
        }
        (Kind::Float, Value::Number(number)) => {
            number.is_i64() || number.as_str().contains(['.', 'e', 'E'])
        }
        (Kind::List(element), Value::Array(values)) => {
            values.iter().all(|value| fits(element, value))
        }
        (Kind::Object(fields), Value::Object(values)) => values.iter().all(|(name, value)| {
            fields
                .iter()
                .find(|field| field.name == *name)
                .is_some_and(|field| fits(&field.ty, value))
        }),
        _ => false,
    }
}

struct ArrayRows<'a> {
    schema: &'a mut Type,
    limit: Option<usize>,
    complete: &'a mut bool,
}

impl<'de> Visitor<'de> for ArrayRows<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of JSON records")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut records: A) -> std::result::Result<(), A::Error> {
        for _ in 0..self.limit.unwrap_or(usize::MAX) {
            let Some(record) = records.next_element()? else {
                return Ok(());
            };
            add_record(self.schema, record).map_err(A::Error::custom)?;
        }
        // Stop the deserializer here so it never visits the unsampled part of the array.
        *self.complete = true;
        Err(A::Error::custom("schema sample complete"))
    }
}

fn object(ty: Type) -> Result<Schema> {
    match ty.kind {
        Kind::Object(fields) => Ok(fields),
        _ => error("JSON schema must describe an object at the root"),
    }
}

fn declared(value: Value) -> Result<Type> {
    let kind = match value {
        Value::String(name) => match name.as_str() {
            "Boolean" => Kind::Boolean,
            "Integer" => Kind::Integer,
            "Decimal" => Kind::Decimal,
            "Float" => Kind::Float,
            "String" => Kind::String,
            "Date" => Kind::Date,
            "Timestamp" => Kind::Timestamp(TimestampPrecision::Microseconds),
            "Timestamp(ns)" => Kind::Timestamp(TimestampPrecision::Nanoseconds),
            "TimestampTZ" => Kind::TimestampTz,
            _ => return error(format!("unknown JSON schema type {name:?}")),
        },
        Value::Object(values) => {
            let fields = values
                .into_iter()
                .map(|(name, value)| Ok(Field::new(name, declared(value)?)))
                .collect::<Result<_>>()?;
            Kind::Object(fields)
        }
        Value::Array(values) => {
            let [element] = <[_; 1]>::try_from(values)
                .map_err(|_| Error("List schema requires exactly one element type".into()))?;
            Kind::List(Box::new(declared(element)?))
        }
        _ => return error("JSON schema types must be strings, objects, or one-element arrays"),
    };
    Ok(Type::new(kind, true))
}

fn inferred(value: Value) -> Result<Type> {
    let kind = match value {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Boolean,
        Value::String(_) => Kind::String,
        Value::Number(number) => {
            let text = number.to_string();
            if text.contains(['.', 'e', 'E']) {
                if decimal_text_fits(&text) {
                    Kind::Decimal
                } else {
                    Kind::Float
                }
            } else {
                if text.parse::<i64>().is_ok() {
                    Kind::Integer
                } else if decimal_text_fits(&text) {
                    Kind::Decimal
                } else {
                    // Float would silently round an identifier.
                    return error(format!(
                        "JSON integer {text} has too many digits for Decimal; declare the field as String or Float in a schema sidecar"
                    ));
                }
            }
        }
        Value::Array(values) => {
            let mut element = Type::new(Kind::Null, true);
            for value in values {
                element = merge(element, inferred(value)?)?;
            }
            Kind::List(Box::new(element))
        }
        Value::Object(values) => {
            let fields = values
                .into_iter()
                .map(|(name, value)| Ok(Field::new(name, inferred(value)?)))
                .collect::<Result<_>>()?;
            Kind::Object(fields)
        }
    };
    Ok(Type::new(kind, true))
}

fn merge(left: Type, right: Type) -> Result<Type> {
    let kind = match (left.kind, right.kind) {
        (Kind::Null, kind) | (kind, Kind::Null) => kind,
        (Kind::Integer, Kind::Decimal) | (Kind::Decimal, Kind::Integer) => Kind::Decimal,
        (Kind::Integer | Kind::Decimal, Kind::Float)
        | (Kind::Float, Kind::Integer | Kind::Decimal) => Kind::Float,
        (Kind::List(left), Kind::List(right)) => Kind::List(Box::new(merge(*left, *right)?)),
        (Kind::Object(left), Kind::Object(right)) => {
            let mut fields: BTreeMap<_, _> = left
                .into_iter()
                .map(|field| (field.name, field.ty))
                .collect();
            for field in right {
                let ty = if let Some(previous) = fields.remove(&field.name) {
                    merge(previous, field.ty)
                        .map_err(|error| Error(format!("field {:?}: {error}", field.name)))?
                } else {
                    field.ty
                };
                fields.insert(field.name, ty);
            }
            Kind::Object(
                fields
                    .into_iter()
                    .map(|(name, ty)| Field { name, ty })
                    .collect(),
            )
        }
        (left, right) if left == right => left,
        (left, right) => {
            return error(format!(
                "incompatible JSON types {} and {}",
                Type::new(left, false),
                Type::new(right, false)
            ));
        }
    };
    Ok(Type::new(kind, true))
}
