use std::{collections::BTreeMap, fs::File, io::BufReader, path::Path};

use serde_json::Value;

use super::io_error;
use crate::{
    Error, Result, error,
    plan::{Field, Kind, Schema, Type},
};

pub(super) fn read(path: &Path) -> Result<Schema> {
    let mut sidecar = path.to_owned();
    sidecar.set_extension("schema.json");
    if sidecar.is_file() {
        let input = File::open(&sidecar).map_err(io_error(&sidecar))?;
        let declaration = serde_json::from_reader(input)
            .map_err(|error| Error(format!("{}: {error}", sidecar.display())))?;
        return declared(declaration)
            .and_then(object)
            .map_err(|error| Error(format!("{}: {error}", sidecar.display())));
    }

    let input = BufReader::new(File::open(path).map_err(io_error(path))?);
    let stream = serde_json::Deserializer::from_reader(input).into_iter::<Value>();
    let mut schema = Type::object(Vec::new(), false);
    for value in stream {
        let value = value.map_err(|error| Error(format!("{}: {error}", path.display())))?;
        let records = match value {
            Value::Array(records) => records,
            value => vec![value],
        };
        for record in records {
            if !record.is_object() {
                return error(format!(
                    "{}: a relation requires JSON objects as rows",
                    path.display()
                ));
            }
            schema = merge(schema, inferred(record)?)
                .map_err(|error| Error(format!("{}: {error}", path.display())))?;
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
    Ok(fields)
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
            "String" => Kind::String,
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
                Kind::Decimal
            } else {
                text.parse::<i64>().map_err(|_| {
                    Error(format!(
                        "JSON integer {text} is outside the signed 64-bit range"
                    ))
                })?;
                Kind::Integer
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
