#![cfg(feature = "duckdb-backend")]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use duckdb::Connection;
use santaql::duckdb_backend::Database;
use serde_json::{Value, json};

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/data")
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "''"))
}

fn sql_rows(connection: &Connection, query: &str) -> Vec<Value> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT to_json(result)::VARCHAR FROM ({query}) AS result"
        ))
        .unwrap_or_else(|error| panic!("{error}\n{query}"));
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap();
    rows.map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}

fn bag(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by_cached_key(Value::to_string);
    rows
}

fn check(database: &Database, query: &str, expected: Vec<Value>, direct: &str) {
    let plan = database
        .plan(query)
        .unwrap_or_else(|error| panic!("{error}\n{query}"));
    let lowered = database.sql(&plan).unwrap();
    let actual = database
        .execute(&plan)
        .unwrap_or_else(|error| panic!("{error}\n{lowered}"));
    let direct = sql_rows(&Connection::open_in_memory().unwrap(), direct);
    assert_eq!(bag(direct), bag(expected.clone()), "direct SQL for {query}");
    assert_eq!(bag(actual), bag(expected), "SantaQL lowered to {lowered}");
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "santaql-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{}: {error}", path.display()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ORDER_SQL: &str = "
    SELECT o.id, o.customer.name AS customerName,
    list_transform(o.lineItems, lambda li:
        CASE WHEN li IS NULL THEN NULL ELSE struct_pack(
            sku := li.sku,
            orderedValue := li.price * li.qty,
            shipmentQuantities := list_transform(li.shipments, lambda s: s.qty),
            orderId := o.id
        ) END
    ) AS lineItems
    FROM ";

#[test]
fn canonical_query_matches_json_and_nested_parquet_and_direct_sql() {
    let expected: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/order-result.json")).unwrap();
    let source = format!("read_json_auto({})", quote(&examples().join("Order.json")));
    let direct = format!("{ORDER_SQL}{source} AS o");
    let query = include_str!("../examples/order.santaql");
    check(
        &Database::open_folder(examples()).unwrap(),
        query,
        expected.clone(),
        &direct,
    );

    let temp = TempDir::new();
    let parquet = temp.0.join("Order.parquet");
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "COPY (SELECT * FROM {source}) TO {} (FORMAT PARQUET)",
            quote(&parquet),
        ))
        .unwrap();
    check(
        &Database::open_folder(&temp.0).unwrap(),
        query,
        expected,
        &format!("{ORDER_SQL}read_parquet({}) AS o", quote(&parquet)),
    );
}

#[test]
fn mixed_folder_supports_csv_json_and_relational_parquet_joins() {
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    let orders = format!("read_json_auto({})", quote(&examples().join("Order.json")));
    let sql = |right: &str, join| {
        format!(
            "SELECT o.id AS orderId, i.item.sku AS sku, p.category, p.stock \
         FROM {orders} o CROSS JOIN LATERAL UNNEST(o.lineItems) AS i(item) \
         {join} {right} p ON i.item.sku = p.sku AND p.active"
        )
    };
    let matched = vec![
        json!({"orderId":"O1","sku":"A","category":"Hardware","stock":10}),
        json!({"orderId":"O1","sku":"A","category":"Hardware","stock":3}),
    ];
    let mut expected = matched.clone();
    expected.push(json!({"orderId":"O1","sku":"B","category":null,"stock":null}));
    check(
        &Database::open_folder(examples()).unwrap(),
        include_str!("../examples/join.santaql"),
        expected.clone(),
        &sql(&source, "LEFT JOIN"),
    );

    let temp = TempDir::new();
    fs::copy(examples().join("Order.json"), temp.0.join("Order.json")).unwrap();
    fs::copy(examples().join("Product.csv"), temp.0.join("Backup.csv")).unwrap();
    let parquet = temp.0.join("Product.parquet");
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "COPY (SELECT * FROM {source}) TO {} (FORMAT PARQUET)",
            quote(&parquet),
        ))
        .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    assert_eq!(database.catalog().len(), 3);
    let source = format!("read_parquet({})", quote(&parquet));
    check(
        &database,
        include_str!("../examples/join.santaql"),
        expected,
        &sql(&source, "LEFT JOIN"),
    );
    check(
        &database,
        &include_str!("../examples/join.santaql").replace("left join", "join"),
        matched,
        &sql(&source, "JOIN"),
    );
}

#[test]
fn grouped_aggregates_and_ordered_collection_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check(
        &database,
        include_str!("../examples/group.santaql"),
        vec![
            json!({"category":"Hardware","products":2,"units":13,"leastStock":3,"mostStock":10,"skus":["A","A"]}),
            json!({"category":"Books","products":1,"units":8,"leastStock":8,"mostStock":8,"skus":["C"]}),
        ],
        &format!(
            "SELECT category, count(*) AS products, sum(stock) AS units, min(stock) AS leastStock, max(stock) AS mostStock, list(sku ORDER BY stock, sku) AS skus FROM {source} WHERE active GROUP BY category"
        ),
    );
    let query = "Product | filter false | aggregate { records: count(), nonNull: count(stock), total: sum(stock), mean: avg(stock), values: collect(sku, stock) }";
    check(
        &database,
        query,
        vec![json!({"records":0,"nonNull":0,"total":null,"mean":null,"values":[]})],
        &format!(
            "SELECT count(*) AS records, count(stock) AS nonNull, sum(stock) AS total, avg(stock) AS mean, coalesce(list(sku ORDER BY stock, sku), []) AS \"values\" FROM {source} WHERE false"
        ),
    );
}

#[test]
fn flatten_and_unnest_retain_duplicates_and_null_elements() {
    let temp = TempDir::new();
    let path = temp.0.join("Nested.jsonl");
    fs::write(
        &path,
        r#"{"id":"A","groups":[["x","x"],null,[],["y",null]]}
{"id":"B","groups":[]}
{"id":"C","groups":null}
"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let direct = format!(
        "SELECT id, flatten(list_transform(groups, lambda g: coalesce(g, [NULL]::VARCHAR[]))) AS vals FROM read_json_auto({})",
        quote(&path),
    );
    check(
        &database,
        "Nested { id, vals: flatten(groups) }",
        vec![
            json!({"id":"A","vals":["x","x",null,"y",null]}),
            json!({"id":"B","vals":[]}),
            json!({"id":"C","vals":null}),
        ],
        &direct,
    );
    let query = "Nested { id, vals: flatten(groups) } | unnest vals as item { id, item }";
    let mut rows = ["x", "x", "y"]
        .into_iter()
        .map(|item| json!({"id":"A","item":item}))
        .collect::<Vec<_>>();
    rows.extend([json!({"id":"A","item":null}), json!({"id":"A","item":null})]);
    check(
        &database,
        query,
        rows,
        &format!("SELECT id, unnest(vals) AS item FROM ({direct})"),
    );
}
