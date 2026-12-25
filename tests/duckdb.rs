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
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_parquet({})", quote(&parquet));
    check(
        &database,
        query,
        expected,
        &format!("{ORDER_SQL}{source} AS o"),
    );
    check(
        &database,
        "Order { id, quantities: lineItems.shipments.qty }",
        vec![
            json!({"id":"O1","quantities":[[2,3],[]]}),
            json!({"id":"O2","quantities":[]}),
        ],
        &format!(
            "SELECT id, list_transform(lineItems, lambda i: list_transform(i.shipments, lambda s: s.qty)) AS quantities FROM {source}"
        ),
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
        matched.clone(),
        &sql(&source, "JOIN"),
    );
    let orders = quote(&temp.0.join("Order.json"));
    let backup = quote(&temp.0.join("Backup.csv"));
    check(
        &database,
        "Order | unnest lineItems as item \
         | join Product [p] on item.sku == p.sku and p.active \
         | join Backup [b] on item.sku == b.sku and p.stock == b.stock \
         { orderId: id, sku: item.sku, category: p.category, stock: b.stock }",
        matched,
        &format!(
            "SELECT o.id AS orderId, i.item.sku AS sku, p.category, b.stock \
                  FROM read_json_auto({orders}) o CROSS JOIN LATERAL UNNEST(o.lineItems) AS i(item) \
                  JOIN {source} p ON i.item.sku = p.sku AND p.active \
                  JOIN read_csv_auto({backup}) b ON i.item.sku = b.sku AND p.stock = b.stock"
        ),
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

#[test]
fn guarded_division_and_three_valued_booleans_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check(
        &database,
        "Product | filter stock != 0 and 10 / stock > 1 { sku, stock }",
        vec![json!({"sku":"A","stock":3}), json!({"sku":"C","stock":8})],
        &format!(
            "SELECT sku, stock FROM {source} WHERE CASE WHEN stock = 0 THEN false ELSE 10 / stock > 1 END"
        ),
    );
    let query = "Product { a: false and 1 / 0 > 1, b: true or 1 / 0 > 1, c: null and false, d: null or true, n: not null }";
    check(
        &database,
        query,
        vec![json!({"a":false,"b":true,"c":false,"d":true,"n":null}); 4],
        &format!(
            "SELECT CASE WHEN false THEN error('division by zero') ELSE false END AS a, \
             CASE WHEN true THEN true ELSE error('division by zero') END AS b, \
             NULL AND false AS c, NULL OR true AS d, NOT NULL AS n FROM {source}"
        ),
    );

    let error = database
        .run("Product | filter 10 / stock > 1 and stock != 0 { sku }")
        .unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
    for query in [
        "Product { ratio: 1 / stock, active } | filter active { ratio }",
        "Product { ratio: null / (1 // stock) }",
        "Product { q: 1 // stock }",
        "Product { q: 1 % stock }",
        "Product { overflow: stock + 9223372036854775807 }",
    ] {
        let error = database.run(query).expect_err(query);
        assert!(
            error.to_string().contains("division by zero")
                || error.to_string().contains("Overflow"),
            "{query}: {error}"
        );
    }
    let reversed_sql = format!(
        "SELECT CASE WHEN stock = 0 THEN error('division by zero') ELSE 10 / stock > 1 AND stock != 0 END FROM {source}"
    );
    let error = Connection::open_in_memory()
        .unwrap()
        .query_row(&reversed_sql, [], |row| row.get::<_, bool>(0))
        .unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
}

#[test]
fn exact_literals_null_arithmetic_and_signed_remainders_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    let expected: Value = serde_json::from_str(
        r#"{"decimal":2.625000000,"quotient":-3,"remainder":-1,"minRemainder":0,"absent":null}"#,
    )
    .unwrap();
    check(
        &database,
        "Product { decimal: 10.5 / 4, quotient: -7 // 2, remainder: -7 % 2, minRemainder: -9223372036854775808 % -1, absent: null / stock }",
        vec![expected; 4],
        &format!(
            "SELECT CAST(10.5 / 4 AS DECIMAL(38,9)) AS decimal, -7 // 2 AS quotient, -7 % 2 AS remainder, \
             '-9223372036854775808'::HUGEINT % -1 AS minRemainder, NULL::DECIMAL(38,9) AS absent FROM {source}"
        ),
    );
}

#[test]
fn nested_missing_fields_and_empty_inputs_use_the_declared_json_schema() {
    let temp = TempDir::new();
    let path = temp.0.join("Special data's.json");
    fs::write(
        &path,
        r#"[
      {"id":"A","vendor":{},"items":[{"qty":2},{"qty":2},null],"text":"2001-02-03"},
      {"id":"B","vendor":null,"items":[],"text":"200"},
      {"id":"C","items":null},
      {"id":"D","items":[{}]}
    ]"#,
    )
    .unwrap();
    fs::write(
        path.with_extension("schema.json"),
        r#"{
      "id":"String","items":[{"qty":"Integer"}],"text":"String","vendor":{"name":"String"}
    }"#,
    )
    .unwrap();
    fs::write(temp.0.join("Empty.json"), "[]").unwrap();
    fs::write(
        temp.0.join("Empty.schema.json"),
        r#"{"items":[{"qty":"Integer"}]}"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    assert_eq!(database.catalog().len(), 2);
    let source = format!(
        "read_json({}, columns = {{id:'VARCHAR', items:'STRUCT(qty BIGINT)[]', text:'VARCHAR', vendor:'STRUCT(name VARCHAR)'}})",
        quote(&path),
    );
    check(
        &database,
        "`Special data's` { id, quantities: items.qty, vendor { name, value: 1 }, text }",
        vec![
            json!({"id":"A","quantities":[2,2,null],"vendor":{"name":null,"value":1},"text":"2001-02-03"}),
            json!({"id":"B","quantities":[],"vendor":null,"text":"200"}),
            json!({"id":"C","quantities":null,"vendor":null,"text":null}),
            json!({"id":"D","quantities":[null],"vendor":null,"text":null}),
        ],
        &format!(
            "SELECT id, list_transform(items, lambda i: i.qty) AS quantities, \
             CASE WHEN vendor IS NULL THEN NULL ELSE struct_pack(name := vendor.name, value := 1) END AS vendor, text FROM {source}"
        ),
    );
    check(
        &database,
        "Empty { quantities: items.qty }",
        vec![],
        &format!(
            "SELECT list_transform(items, lambda i: i.qty) AS quantities FROM read_json({}, columns = {{items:'STRUCT(qty BIGINT)[]'}})",
            quote(&temp.0.join("Empty.json"))
        ),
    );
}

#[test]
fn null_only_and_empty_object_fields_survive_projection() {
    let temp = TempDir::new();
    let path = temp.0.join("Data.json");
    fs::write(&path, r#"[{"v":null,"o":{}},{"v":null,"o":null}]"#).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!(
        "read_json({}, columns = {{v:'VARCHAR', o:'JSON'}})",
        quote(&path)
    );
    check(
        &database,
        "Data { n: v + 1, m: -v, o, built: o { n: 1 } }",
        vec![
            json!({"n":null,"m":null,"o":{},"built":{"n":1}}),
            json!({"n":null,"m":null,"o":null,"built":null}),
        ],
        &format!(
            "SELECT NULL::BIGINT AS n, NULL::BIGINT AS m, o, CASE WHEN o IS NULL THEN NULL ELSE struct_pack(n := 1) END AS built FROM {source}"
        ),
    );
}

#[test]
fn distinct_and_ordered_limit_match_direct_sql_including_row_order() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    let query = "Product { sku } | distinct | order by sku desc | limit 2";
    let expected = [json!({"sku":"C"}), json!({"sku":"B"})];
    let direct = format!("SELECT DISTINCT sku FROM {source} ORDER BY sku DESC NULLS LAST LIMIT 2");
    assert_eq!(
        sql_rows(&Connection::open_in_memory().unwrap(), &direct),
        expected
    );
    assert_eq!(database.run(query).unwrap(), expected);
    check(
        &database,
        "Product | limit 2 | aggregate { rows: count() }",
        vec![json!({"rows":2})],
        &format!("SELECT count(*) AS rows FROM (SELECT * FROM {source} LIMIT 2)"),
    );
}

#[test]
fn named_relation_collects_whole_rows_and_unnests_back_into_a_bag() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    let query = "Product [p] | aggregate { products: collect(p, p.stock) } as Packed Packed | unnest products as product { ...product }";
    let direct = format!(
        "SELECT unnest(item) FROM (SELECT unnest(list(p ORDER BY p.stock)) AS item FROM {source} p)"
    );
    let expected = sql_rows(
        &Connection::open_in_memory().unwrap(),
        &format!("SELECT * FROM {source}"),
    );
    check(&database, query, expected, &direct);
}

#[test]
fn cli_exposes_rows_plan_and_duckdb_sql() {
    use std::process::Command;
    let binary = env!("CARGO_BIN_EXE_santaql");
    let query = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/order.santaql");
    let cli = |mode: Option<&str>| {
        let output = Command::new(binary)
            .arg("--data")
            .arg(examples())
            .args(mode)
            .arg(&query)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let rows: Vec<Value> = serde_json::from_str(&cli(None)).unwrap();
    let expected = serde_json::from_str(include_str!("fixtures/order-result.json")).unwrap();
    assert_eq!(bag(rows), bag(expected));
    assert!(cli(Some("--plan")).contains("Project %0 -> Bag"));
    let sql = cli(Some("--sql"));
    assert!(sql.contains("AS MATERIALIZED") && sql.contains("list_transform"));
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
}

#[test]
fn filter_braces_projection_scope_and_nullable_spread_match_direct_sql() {
    let temp = TempDir::new();
    let path = temp.0.join("Scope.json");
    fs::write(
        &path,
        r#"[
      {"id":"A","price":30,"cost":12,"vendor":{"active":true,"name":"Acme"}},
      {"id":"B","price":30,"cost":8,"vendor":{"active":true}},
      {"id":"C","price":30,"cost":12,"vendor":null},
      {"id":"D","price":30,"cost":12,"vendor":{"active":false}}
    ]"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_json_auto({})", quote(&path));
    let query = "Scope | filter (vendor { active }).active { id, price: cost, cost: price } as Swapped Swapped | filter price > 10 { id, price, cost }";
    check(
        &database,
        query,
        vec![json!({"id":"A","price":12,"cost":30})],
        &format!(
            "SELECT * FROM (SELECT id, cost AS price, price AS cost FROM {source} WHERE vendor.active) AS swapped WHERE price > 10"
        ),
    );
    check(
        &database,
        "Scope | filter vendor is null { id, ...vendor }",
        vec![json!({"id":"C","active":null,"name":null})],
        &format!(
            "SELECT id, vendor.active AS active, vendor.name AS name FROM {source} WHERE vendor IS NULL"
        ),
    );
}

#[test]
fn decimal_csv_and_json_widening_preserve_exact_values() {
    let temp = TempDir::new();
    let csv = temp.0.join("Prices.csv");
    let json = temp.0.join("PricesJson.json");
    fs::write(&csv, "id,price\nA,1234567890123456.123456789\nB,0.125\n").unwrap();
    fs::write(
        &json,
        r#"[{"id":"A","price":9223372036854775807},{"id":"B","price":0.125}]"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let expected = serde_json::from_str(
        r#"[{"id":"A","price":1234567890123456.123456789},{"id":"B","price":0.125000000}]"#,
    )
    .unwrap();
    check(
        &database,
        "Prices { id, price }",
        expected,
        &format!(
            "SELECT * FROM read_csv({}, header = true, types = {{price: 'DECIMAL(38,9)'}})",
            quote(&csv)
        ),
    );
    let expected = serde_json::from_str(
        r#"[{"id":"A","price":9223372036854775807.000000000},{"id":"B","price":0.125000000}]"#,
    )
    .unwrap();
    check(
        &database,
        "PricesJson { id, price }",
        expected,
        &format!(
            "SELECT * FROM read_json({}, columns = {{id:'VARCHAR',price:'DECIMAL(38,9)'}})",
            quote(&json)
        ),
    );
}

#[test]
fn list_and_object_literals_and_length_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check(
        &database,
        "Product | filter stock == 10 { sizes: [stock, 2, null], count: length([stock, 2, null]), info: { chars: length(sku + '-item'), enabled: not (stock < 2) } }",
        vec![json!({"sizes":[10,2,null],"count":3,"info":{"chars":6,"enabled":true}})],
        &format!(
            "SELECT [stock, 2, NULL] AS sizes, len([stock, 2, NULL]) AS count, struct_pack(chars := len(sku || '-item'), enabled := NOT (stock < 2)) AS info FROM {source} WHERE stock = 10"
        ),
    );
}
