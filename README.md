# SantaQL

SantaQL is a read-only query language for tables and nested data. The Rust compiler binds a query against a file catalog and produces a typed logical plan. The DuckDB adapter lowers the plan to SQL and runs it in the same process.

## Run the examples

Build with a Rust toolchain and a C++ compiler. Cargo builds DuckDB and its JSON and Parquet readers into the executable.

```sh
cargo build --release --locked
./target/release/santaql --data examples/data examples/order.santaql
./target/release/santaql --data examples/data examples/join.santaql
./target/release/santaql --data examples/data examples/group.santaql
```

The CLI prints a JSON array. Pass `--plan` to see types and resolved bindings, or `--sql` to print the DuckDB SQL script. Use `--query 'Product { sku, stock }'` for inline queries or `-` to read a query from standard input.

## Query a folder

Put CSV, JSON, JSONL, and Parquet files together in one directory. SantaQL uses the file stem as the case-sensitive relation name, so `Order.json` is `Order` and `Product.csv` is `Product`. File stems must be unique. Use backticks around names with spaces or punctuation. CSV uses a header row. JSON accepts records, arrays of records, and newline-delimited records. Parquet accepts tables with scalar fields as well as nested records and Lists.

```text
Order [o] {
    id,
    customerName: customer.name,
    lineItems [li] {
        sku,
        orderedValue: li.price * li.qty,
        shipmentQuantities: shipments.qty,
        orderId: o.id,
    },
}
```

The result keeps one row per order. Dot follows fields through ordered Lists, preserving their shape and positions. Braces map over the immediate elements of a List. `o.id` resolves to the order from inside the line-item projection. Each projection field reads the same input scope. Subsequent stages see the emitted fields.

JSON data supplies field types across the whole file. Where a source is empty or a List is always empty or null, add a companion schema file such as `Order.schema.json` describing its fields. Strings in this file name scalar types. A one-element array declares a List type.

```json
{
  "id": "String",
  "customer": {"name": "String"},
  "lineItems": [
    {"sku": "String", "price": "Integer", "qty": "Integer", "shipments": [{"qty": "Integer"}]}
  ]
}
```

## Query operations

| Syntax | Behavior |
| --- | --- |
| `Product [p] \| filter p.active { sku }` | Keeps rows with a true predicate. The first top-level brace starts the projection. |
| `Product { sku, stock } as InStock` followed by `InStock { sku }` | Names a relation for later use in the same document. |
| `Order \| unnest lineItems as item` | Emits one row per immediate List element, with the original fields and an `item` field. Empty and null Lists emit zero rows. Null elements emit rows with a null `item`. |
| `Order \| unnest lineItems as item \| left join Product [p] on item.sku == p.sku` | Adds the matching right row as Object `p`. Multiple matches multiply rows. Unmatched left rows get null `p`. Omit `left` for an inner join. |
| `Product \| group { category } { units: sum(stock), products: count() }` | Emits the grouping fields and aggregate results. Use `aggregate { ... }` for a single global group. |
| `Product [p] \| aggregate { items: collect(p, p.stock, p.sku) }` | Collects rows into an ordered List within one result record. `collect` retains duplicates and null arguments. It requires an ordering expression and uses the collected value to break ties. |
| `Catalog { items: flatten(groups) }` | Removes one List level. A null outer List stays null, and each null inner List contributes one null element. |
| `Product { sku } \| distinct \| order by sku asc \| limit 2` | Removes duplicate projected records, then returns the first two by SKU. Explicit ordering puts nulls last and breaks ties using the emitted fields. A bare `limit` can choose any rows from the Bag. |

Aggregates include `count()`, `count(value)`, `sum`, `avg`, `min`, `max`, and `collect`. Global aggregation of an empty Bag yields one row with zero counts, null numeric results, and empty collected Lists. Bags retain duplicates by default. Explicit `order by` controls the result order when it is the final stage, including when paired with `limit`.

## Implementation notes

- Integers are signed 64-bit, and Decimal results use precision 38 and scale 9. Fractional division and average use DuckDB arithmetic before conversion to that scale. Decimal intermediates are subject to DuckDB’s range and precision limits.
- Boolean expressions short-circuit left to right. Ordinary comparisons propagate null, and `is null` and `is not null` test for null. A division operator checks evaluated operands for null before it checks for a zero divisor.
- Projection and binding names are case-sensitive. The DuckDB adapter rejects fields that differ only by case within a record. Dates, timestamps, maps, and other specialized Parquet types are outside the supported type set.
- The compiler currently emits the typed logical plan directly. The DuckDB adapter uses materialized stages and preserves evaluation behavior for filters that follow projections.

Run `cargo test --locked` for the canonical plan snapshot and execution tests. The integration tests generate real flat and nested Parquet fixtures and compare SantaQL results to independently written DuckDB SQL, including mixed-format joins and ordered collections.
