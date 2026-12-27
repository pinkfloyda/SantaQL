use std::io::{self, Write};

use santaql::plan::{Catalog, Field, Kind, Type, display_name};

pub(super) fn write_catalog(out: &mut impl Write, catalog: &Catalog) -> io::Result<()> {
    for (index, (name, fields)) in catalog.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        write_relation(out, name, fields)?;
    }
    Ok(())
}

pub(super) fn write_relation(out: &mut impl Write, name: &str, fields: &[Field]) -> io::Result<()> {
    write!(out, "{}: Bag<", display_name(name))?;
    write_schema_object(out, fields, 0)?;
    writeln!(out, ">")
}

fn write_schema_object(out: &mut impl Write, fields: &[Field], indent: usize) -> io::Result<()> {
    if fields.is_empty() {
        return write!(out, "{{}}");
    }
    writeln!(out, "{{")?;
    for field in fields {
        write!(
            out,
            "{:width$}{}: ",
            "",
            display_name(&field.name),
            width = indent + 2
        )?;
        write_schema_type(out, &field.ty.kind, indent + 2)?;
        writeln!(out)?;
    }
    write!(out, "{:indent$}}}", "")
}

fn write_schema_type(out: &mut impl Write, kind: &Kind, indent: usize) -> io::Result<()> {
    match kind {
        Kind::Object(fields) => write_schema_object(out, fields, indent),
        Kind::List(element) => {
            write!(out, "List<")?;
            write_schema_type(out, &element.kind, indent)?;
            write!(out, ">")
        }
        _ => write!(out, "{:#}", Type::new(kind.clone(), false)),
    }
}
