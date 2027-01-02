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
    check_result(database, query, expected, direct, None);
}

fn check_result(
    database: &Database,
    query: &str,
    expected: Vec<Value>,
    direct: &str,
    collected: Option<&str>,
) {
    let plan = database
        .plan(query)
        .unwrap_or_else(|error| panic!("{error}\n{query}"));
    let lowered = database.sql(&plan).unwrap();
    let actual = database
        .execute(&plan)
        .unwrap_or_else(|error| panic!("{error}\n{lowered}"));
    let direct = sql_rows(&Connection::open_in_memory().unwrap(), direct);
    // Compare only the specified collection in any order. Lists inside its elements
    // still have meaningful positions, as do all other List-valued fields.
    let normalize = |mut rows: Vec<Value>| {
        if let Some(field) = collected {
            for row in &mut rows {
                row[field]
                    .as_array_mut()
                    .unwrap()
                    .sort_by_cached_key(Value::to_string);
            }
        }
        bag(rows)
    };
    let expected = normalize(expected);
    assert_eq!(normalize(direct), expected, "direct SQL for {query}");
    assert_eq!(normalize(actual), expected, "SantaQL lowered to {lowered}");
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
fn nested_lists_preserve_shape_and_bind_each_immediate_item() {
    let temp = TempDir::new();
    let path = temp.0.join("Catalog.jsonl");
    fs::write(
        &path,
        r#"{"id":1,"groups":[[{"sku":"A"},{"sku":"A"},null],[],null,[{"sku":"C"}]]}
{"id":2,"groups":[]}
{"id":3,"groups":null}
{"id":4,"groups":[null]}"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_json_auto({})", quote(&path));
    check(
        &database,
        "Catalog [c] { id, codes: groups.sku, groups [g] {
            products: g [p] { code: p.sku, parent: c.id }
        } }",
        vec![
            json!({"id":1,"codes":[["A","A",null],[],null,["C"]],"groups":[
                {"products":[{"code":"A","parent":1},{"code":"A","parent":1},null]},
                {"products":[]},null,{"products":[{"code":"C","parent":1}]}
            ]}),
            json!({"id":2,"codes":[],"groups":[]}),
            json!({"id":3,"codes":null,"groups":null}),
            json!({"id":4,"codes":[null],"groups":[null]}),
        ],
        &format!(
            "SELECT id, list_transform(c.groups, lambda g: list_transform(g, lambda p: p.sku)) AS codes,
             list_transform(c.groups, lambda g: CASE WHEN g IS NOT NULL THEN struct_pack(
                 products := list_transform(g, lambda p: CASE WHEN p IS NOT NULL THEN
                     struct_pack(code := p.sku, parent := c.id) END)
             ) END) AS groups FROM {source} c"
        ),
    );
    database.plan("Catalog { groups [g] { sku } }").unwrap_err();

    // A null entry must skip the body even when the body does not reference it.
    check(
        &database,
        "Catalog | filter id > 1 { id, groups { value: 1 / 0 } }",
        vec![
            json!({"id":2,"groups":[]}),
            json!({"id":3,"groups":null}),
            json!({"id":4,"groups":[null]}),
        ],
        &format!("SELECT id, groups FROM {source} WHERE id > 1"),
    );
}

#[test]
fn three_valued_logic_covers_every_pair_and_nullable_guards() {
    let temp = TempDir::new();
    let path = temp.0.join("Flags.json");
    let mut inputs = Vec::new();
    let mut expected = Vec::new();
    let states = [Some(true), Some(false), None];
    for a in states {
        for b in states {
            inputs.push(json!({"a":a,"b":b}));
            let and = match (a, b) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            let or = match (a, b) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            };
            expected.push(json!({"a":a,"b":b,"conj":and,"disj":or,"neg":a.map(|v| !v)}));
        }
    }
    fs::write(&path, serde_json::to_vec(&inputs).unwrap()).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    check(
        &database,
        "Flags { a, b, conj: a and b, disj: a or b, neg: not a }",
        expected,
        &format!(
            "SELECT a, b, a AND b AS conj, a OR b AS disj, NOT a AS neg FROM read_json_auto({})",
            quote(&path)
        ),
    );
    for op in ["and", "or"] {
        let query = format!("Flags | filter a is null {{ result: a {op} 1 / 0 > 0 }}");
        let error = database.run(&query).expect_err(&query);
        assert!(error.to_string().contains("division by zero"), "{error}");
    }
}

#[test]
fn quoted_field_names_and_nullable_scalar_projections_match_direct_sql() {
    let temp = TempDir::new();
    let path = temp.0.join("Prices.json");
    fs::write(
        &path,
        r#"[{"vendor.city":"Paris","vendor":{"city":"Lyon"},"unit-price":125},
            {"vendor":null,"unit-price":null}]"#,
    )
    .unwrap();
    check(
        &Database::open_folder(&temp.0).unwrap(),
        "Prices { flat: `vendor.city`, nested: vendor.city, `unit-price` p { amount: p, tax: p * 0.08 } }",
        serde_json::from_str(
            r#"[
            {"flat":"Paris","nested":"Lyon","unit-price":{"amount":125,"tax":10.000000000}},
            {"flat":null,"nested":null,"unit-price":null}
        ]"#,
        )
        .unwrap(),
        &format!(
            r#"SELECT "vendor.city" AS flat, vendor.city AS nested,
                CASE WHEN "unit-price" IS NOT NULL THEN struct_pack(
                    amount := "unit-price", tax := ("unit-price" * 0.08)::DECIMAL(38,9)
                ) END AS "unit-price" FROM read_json_auto({})"#,
            quote(&path)
        ),
    );
}

#[test]
fn filtered_relation_can_be_reused_on_both_sides_of_a_join() {
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check(
        &Database::open_folder(examples()).unwrap(),
        "Product | filter active as Active
         Active [p] | join Active [q] on p.sku == q.sku and p.stock < q.stock
         { sku, gap: q.stock - stock }",
        vec![json!({"sku":"A","gap":7})],
        &format!(
            "WITH available AS (SELECT * FROM {source} WHERE active)
             SELECT p.sku, q.stock - p.stock AS gap FROM available p
             JOIN available q ON p.sku = q.sku AND p.stock < q.stock"
        ),
    );
}

#[test]
fn grouping_stock_before_joining_preserves_one_row_per_order_line() {
    let products = quote(&examples().join("Product.csv"));
    let orders = quote(&examples().join("Order.json"));
    check(
        &Database::open_folder(examples()).unwrap(),
        include_str!("../examples/availability.santaql"),
        vec![
            json!({"id":"O1","sku":"A","ordered":5,"available":13,"value":50}),
            json!({"id":"O1","sku":"B","ordered":1,"available":null,"value":20}),
        ],
        &format!(
            "WITH stock AS (SELECT sku, sum(stock) AS units FROM read_csv_auto({products})
                            WHERE active GROUP BY sku)
             SELECT o.id, i.sku, i.qty AS ordered, s.units AS available, i.price * i.qty AS value
             FROM read_json_auto({orders}) o CROSS JOIN UNNEST(o.lineItems) AS lines(i)
             LEFT JOIN stock s ON i.sku = s.sku ORDER BY o.id, i.sku"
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
        "Order | expand lineItems as item \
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
fn nested_parquet_orders_join_prices_csv_stock_and_jsonl_customers() {
    let folder = examples().with_file_name("mixed");
    let database = Database::open_folder(&folder).unwrap();
    let orders = quote(&folder.join("Orders.parquet"));
    let prices = quote(&folder.join("Prices.parquet"));
    let inventory = quote(&folder.join("Inventory.csv"));
    let customers = quote(&folder.join("Customers.jsonl"));
    let query = include_str!("../examples/mixed.santaql");
    let direct = format!(
        "WITH stock AS (
            SELECT sku, sum(units) AS units FROM read_csv_auto({inventory}) WHERE active GROUP BY sku
         )
         SELECT o.id, c.profile.name AS customer, i.sku, i.qty,
                list_transform(i.shipments, lambda s: s.qty) AS shipped,
                w.units AS available, (i.qty * p.price)::DECIMAL(38,9) AS value
         FROM read_parquet({orders}) o CROSS JOIN UNNEST(o.items) AS lines(i)
         LEFT JOIN read_parquet({prices}) p ON p.sku = i.sku
         LEFT JOIN stock w ON w.sku = i.sku
         LEFT JOIN read_json_auto({customers}) c ON c.id = o.customerId
         ORDER BY o.id, i.sku, i.qty"
    );
    let expected: Vec<Value> = serde_json::from_str(r#"[
        {"id":"O1","customer":"Ada","sku":"A","qty":2,"shipped":[1,1],"available":13,"value":25.000000000},
        {"id":"O1","customer":"Ada","sku":"B","qty":1,"shipped":[],"available":null,"value":7.250000000},
        {"id":"O2","customer":null,"sku":"A","qty":1,"shipped":[1],"available":13,"value":12.500000000},
        {"id":"O2","customer":null,"sku":"X","qty":3,"shipped":null,"available":4,"value":null},
        {"id":"O3","customer":"Sam","sku":null,"qty":2,"shipped":[null],"available":null,"value":null},
        {"id":"O3","customer":"Sam","sku":null,"qty":null,"shipped":null,"available":null,"value":null}
    ]"#).unwrap();
    assert_eq!(
        sql_rows(&Connection::open_in_memory().unwrap(), &direct),
        expected
    );
    assert_eq!(database.run(query).unwrap(), expected);

    check(
        &database,
        &format!("{query} | stats {{ lines: count(), priced: count(value), total: sum(value) }}"),
        serde_json::from_str(r#"[{"lines":6,"priced":3,"total":44.750000000}]"#).unwrap(),
        &format!(
            "SELECT count(*) AS lines, count(value) AS priced, sum(value) AS total FROM ({direct})"
        ),
    );
}

#[test]
fn parquet_inner_join_excludes_null_keys_and_raw_stock_multiplies_matches() {
    let folder = examples().with_file_name("mixed");
    let database = Database::open_folder(&folder).unwrap();
    let orders = quote(&folder.join("Orders.parquet"));
    let prices = quote(&folder.join("Prices.parquet"));
    let inventory = quote(&folder.join("Inventory.csv"));
    check(
        &database,
        "Orders | expand items as item | join Prices [p] on item.sku == p.sku
         | group by item.sku { units: sum(item.qty), total: sum(item.qty * p.price) }",
        serde_json::from_str(
            r#"[
            {"sku":"A","units":3,"total":37.500000000},
            {"sku":"B","units":1,"total":7.250000000}
        ]"#,
        )
        .unwrap(),
        &format!(
            "SELECT i.sku, sum(i.qty) AS units, sum(i.qty * p.price)::DECIMAL(38,9) AS total
             FROM read_parquet({orders}) o CROSS JOIN UNNEST(o.items) AS lines(i)
             JOIN read_parquet({prices}) p ON p.sku = i.sku GROUP BY i.sku"
        ),
    );
    // Both orders containing A match two active warehouses each.
    check(
        &database,
        "Orders | expand items as item
         | left join Prices [p] on item.sku == p.sku
         | left join Inventory [w] on item.sku == w.sku and w.active
         | stats { lines: count(), priced: count(p.price), total: sum(item.qty * p.price) }",
        serde_json::from_str(r#"[{"lines":8,"priced":5,"total":82.250000000}]"#).unwrap(),
        &format!(
            "SELECT count(*) AS lines, count(p.price) AS priced, sum(i.qty * p.price)::DECIMAL(38,9) AS total
             FROM read_parquet({orders}) o CROSS JOIN UNNEST(o.items) AS lines(i)
             LEFT JOIN read_parquet({prices}) p ON p.sku = i.sku
             LEFT JOIN read_csv_auto({inventory}) w ON w.sku = i.sku AND w.active"
        ),
    );
}

#[test]
fn grouping_distinguishes_a_path_from_a_literal_dotted_field() {
    let temp = TempDir::new();
    let path = temp.0.join("Sales.json");
    fs::write(
        &path,
        r#"[
        {"item":{"sku":"A"},"item.sku":"external"},
        {"item":{"sku":"A"},"item.sku":"external"},
        {"item":{"sku":"A"},"item.sku":"other"}
    ]"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_json_auto({})", quote(&path));
    check(
        &database,
        "Sales | group by item.sku, `item.sku` { n: count() }
         { sku, original: `item.sku`, n }",
        vec![
            json!({"sku":"A","original":"external","n":2}),
            json!({"sku":"A","original":"other","n":1}),
        ],
        &format!(
            r#"SELECT s.item.sku AS sku, s."item.sku" AS original, count(*) AS n
                    FROM {source} s GROUP BY s.item.sku, s."item.sku""#
        ),
    );
    check(
        &database,
        "Sales | group by item.sku as `item.sku` { n: count() } { `item.sku`, n }",
        vec![json!({"item.sku":"A","n":3})],
        &format!(
            r#"SELECT s.item.sku AS "item.sku", count(*) AS n
                    FROM {source} s GROUP BY s.item.sku"#
        ),
    );
}

#[test]
fn group_by_aliases_and_multiple_keys_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check(
        &database,
        "Product | group by category dept, active { units: sum(stock) }",
        vec![
            json!({"dept":"Books","active":false,"units":0}),
            json!({"dept":"Books","active":true,"units":8}),
            json!({"dept":"Hardware","active":true,"units":13}),
        ],
        &format!(
            "SELECT category AS dept, active, sum(stock) AS units FROM {source} GROUP BY category, active"
        ),
    );
    check(
        &database,
        "Product [p] | group by p.category as dept, p.stock // 5 bucket
         { units: sum(p.stock) } as Totals
         Totals | filter bucket > 0 { dept, doubled: units * 2 }",
        vec![
            json!({"dept":"Books","doubled":16}),
            json!({"dept":"Hardware","doubled":20}),
        ],
        &format!(
            "SELECT category AS dept, sum(stock) * 2 AS doubled FROM {source}
                  GROUP BY category, stock // 5 HAVING stock // 5 > 0"
        ),
    );
}

#[test]
fn stats_and_groups_count_containers_and_collect_whole_values() {
    let temp = TempDir::new();
    let path = temp.0.join("Batch.json");
    fs::write(
        &path,
        r#"[
        {"owner":{"name":"Ada"},"items":[2,1]},
        {"owner":{"name":null},"items":[]},
        {"owner":{},"items":[null]},
        {"owner":null,"items":null}
    ]"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_json_auto({})", quote(&path));
    check_result(
        &db,
        "Batch | stats { batches: count(), owners: count(owner), names: count(owner.name),
            lists: count(items), positions: sum(length(items)), contents: collect(items) }",
        vec![json!({"batches":4,"owners":3,"names":1,"lists":3,"positions":3,
            "contents":[[2,1],[],[null],null]})],
        &format!("SELECT count(*) AS batches, count(owner) AS owners, count(owner.name) AS names,
            count(items) AS lists, sum(len(items)) AS positions, list(items) AS contents FROM {source}"),
        Some("contents"),
    );
    check_result(
        &db,
        "Batch | group by owner.name { owners: count(owner), lists: count(items), people: collect(owner) }",
        vec![
            json!({"name":"Ada","owners":1,"lists":1,"people":[{"name":"Ada"}]}),
            json!({"name":null,"owners":2,"lists":2,"people":[{"name":null},{"name":null},null]}),
        ],
        &format!(
            "SELECT owner.name AS name, count(owner) AS owners, count(items) AS lists,
            list(owner) AS people FROM {source} GROUP BY owner.name"
        ),
        Some("people"),
    );
}

#[test]
fn stats_summarizes_the_entire_input_and_supports_following_projections() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check_result(
        &database,
        include_str!("../examples/stats.santaql"),
        serde_json::from_str(r#"[{"products":3,"units":21,"meanStock":7.000000000,
            "leastStock":3,"mostStock":10,"skus":["A","C","A"]}]"#).unwrap(),
        &format!("SELECT count(*) AS products, sum(stock) AS units, avg(stock)::DECIMAL(38,9) AS meanStock,
            min(stock) AS leastStock, max(stock) AS mostStock, list(sku) AS skus
            FROM {source} WHERE active"),
        Some("skus"),
    );
    check(
        &database,
        "Product | group by category { units: sum(stock) }
         | stats { categories: count(), low: min(units), high: max(units) }
         { categories, spread: high - low }",
        vec![json!({"categories":2,"spread":5})],
        &format!(
            "SELECT count(*) AS categories, max(units) - min(units) AS spread
            FROM (SELECT sum(stock) AS units FROM {source} GROUP BY category)"
        ),
    );
}

#[test]
fn grouped_aggregates_and_collection_match_direct_sql() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    check_result(
        &database,
        include_str!("../examples/group.santaql"),
        vec![
            json!({"category":"Hardware","products":2,"units":13,"leastStock":3,"mostStock":10,"skus":["A","A"]}),
            json!({"category":"Books","products":1,"units":8,"leastStock":8,"mostStock":8,"skus":["C"]}),
        ],
        &format!(
            "SELECT category, count(*) AS products, sum(stock) AS units, min(stock) AS leastStock, max(stock) AS mostStock, list(sku) AS skus FROM {source} WHERE active GROUP BY category"
        ),
        Some("skus"),
    );
    let query = "Product | filter false | stats { records: count(), nonNull: count(stock), total: sum(stock), mean: avg(stock), values: collect(sku) }";
    check(
        &database,
        query,
        vec![json!({"records":0,"nonNull":0,"total":null,"mean":null,"values":[]})],
        &format!(
            "SELECT count(*) AS records, count(stock) AS nonNull, sum(stock) AS total, avg(stock) AS mean, coalesce(list(sku), []) AS \"values\" FROM {source} WHERE false"
        ),
    );
}

#[test]
fn flatten_and_expand_retain_duplicates_and_null_elements() {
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
    let query = "Nested { id, vals: flatten(groups) } | expand vals as item { id, item }";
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
fn integer_overflow_survives_filter_simplification_and_short_circuiting() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Csv.csv"),
        "id,k\n5,5\n9223372036854775807,0\n-9223372036854775808,0\n,6\n",
    )
    .unwrap();
    let path = temp.0.join("Parquet.parquet");
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "COPY (SELECT * FROM (VALUES (5::BIGINT, 5), (9223372036854775807::BIGINT, 0),
            (CAST('-9223372036854775808' AS BIGINT), 0), (NULL, 6)) AS t(id, k))
         TO {} (FORMAT PARQUET)",
            quote(&path),
        ))
        .unwrap();

    let database = Database::open_folder(&temp.0).unwrap();
    for relation in ["Csv", "Parquet"] {
        for comparison in ["id + 1 == 6", "id - 1 == 4", "id * 2 == 10", "-id == -5"] {
            let error = database
                .run(&format!(
                    "{relation} | filter {comparison} and k == 5 {{ id }}"
                ))
                .unwrap_err();
            assert!(
                error.to_string().contains("Overflow in Integer arithmetic"),
                "{relation}: {comparison}: {error}"
            );
            let guarded = database
                .run(&format!(
                    "{relation} | filter k == 5 and {comparison} {{ id }}"
                ))
                .unwrap();
            assert_eq!(guarded, [json!({"id":5})]);
        }
        let nullable = database.run(&format!("{relation} | filter k == 6 {{ add: id + 1, sub: id - 1, mul: id * 2, negated: -id }}")).unwrap();
        assert_eq!(
            nullable,
            [json!({"add":null,"sub":null,"mul":null,"negated":null})]
        );
    }
}

#[test]
fn decimal_products_check_overflow_at_the_result_scale() {
    let temp = TempDir::new();
    fs::write(temp.0.join("Numbers.csv"), "x\n100000000000.5\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let rows = db
        .run(
            "Numbers { product: x * x, negative: -x * x,
        fractional: decimal('100000000000.123456789') * decimal('100000000000.987654321'),
        boundary: decimal('99999999999999999999999999999.999999999') * 1.0,
        rounded: decimal('99999999999999999999999999999.999999999') * -0.5,
        missing: x * null }",
        )
        .unwrap();
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{
        "product":10000000000100000000000.250000000,
        "negative":-10000000000100000000000.250000000,
        "fractional":10000000000111111111000.121932631,
        "boundary":99999999999999999999999999999.999999999,
        "rounded":-50000000000000000000000000000.000000000,
        "missing":null
    }]"#,
    )
    .unwrap();
    assert_eq!(rows, expected);
    let error = db
        .run("Numbers { tooLarge: x * decimal('100000000000000000000') }")
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Overflow in Decimal multiplication"),
        "{error}"
    );
}

#[test]
fn integer_sums_preserve_exact_results_outside_the_signed_64_bit_range() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Numbers.csv"),
        "n,category\n9223372036854775807,A\n1,A\n-9223372036854775808,B\n-1,B\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let query = "Numbers | group by category { total: sum(n) } | order by category";
    let plan = db.plan(query).unwrap();
    assert_eq!(plan.schema[1].ty.kind, santaql::plan::Kind::WideInteger);
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"category":"A","total":9223372036854775808},{"category":"B","total":-9223372036854775809}]"#,
    ).unwrap();
    assert_eq!(db.execute(&plan).unwrap(), expected);
    let (json, _) = db.execute_json(&plan).unwrap();
    assert_eq!(serde_json::from_str::<Vec<Value>>(&json).unwrap(), expected);

    let query = "Numbers | filter category == 'A' | stats { total: sum(n) }
        { above: total > 9223372036854775807, next: total + 1, half: total // 2, remainder: total % 3 }";
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"above":true,"next":9223372036854775809,"half":4611686018427387904,"remainder":2}]"#,
    )
    .unwrap();
    assert_eq!(db.run(query).unwrap(), expected);
    assert_eq!(
        db.run("Numbers | filter false | stats { total: sum(n) }")
            .unwrap(),
        [json!({"total":null})]
    );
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
        "Product | limit 2 | stats { rows: count() }",
        vec![json!({"rows":2})],
        &format!("SELECT count(*) AS rows FROM (SELECT * FROM {source} LIMIT 2)"),
    );
}

#[test]
fn dot_and_braces_keep_positions_while_filter_selects_parent_rows() {
    let folder = examples().with_file_name("collections");
    let database = Database::open_folder(&folder).unwrap();
    let source = format!("read_json_auto({})", quote(&folder.join("Batch.json")));
    check(
        &database,
        "Batch { id, name: owner.name, codes: items.code }",
        vec![
            json!({"id":1,"name":"Ada","codes":["B","A","A",null]}),
            json!({"id":2,"name":null,"codes":[]}),
            json!({"id":3,"name":"Bo","codes":null}),
            json!({"id":4,"name":null,"codes":[null]}),
        ],
        &format!(
            "SELECT id, owner.name AS name, list_transform(items, lambda i: i.code) AS codes FROM {source}"
        ),
    );
    check(
        &database,
        "Batch as [b] | filter b.active {
            id, owner as o { who: o.name }, items as [i] { batch: b.id, code: i.code }
        }",
        vec![
            json!({"id":1,"owner":{"who":"Ada"},"items":[
                {"batch":1,"code":"B"},{"batch":1,"code":"A"},{"batch":1,"code":"A"},null
            ]}),
            json!({"id":2,"owner":null,"items":[]}),
        ],
        &format!("SELECT id, CASE WHEN owner IS NOT NULL THEN struct_pack(who := owner.name) END AS owner,
            list_transform(items, lambda i: CASE WHEN i IS NOT NULL THEN
                struct_pack(batch := b.id, code := i.code) END) AS items FROM {source} b WHERE active"),
    );
}

#[test]
fn whole_row_collection_round_trips_nested_lists_and_duplicate_rows() {
    let folder = examples().with_file_name("collections");
    let database = Database::open_folder(&folder).unwrap();
    let source = format!("read_json_auto({})", quote(&folder.join("Batch.json")));
    let packed = "Batch [b] | stats { batches: collect(b) }";
    check_result(
        &database,
        &format!("{packed} {{ batches {{ id, codes: items.code }} }}"),
        vec![json!({"batches":[
            {"id":1,"codes":["B","A","A",null]}, {"id":2,"codes":[]},
            {"id":3,"codes":null}, {"id":4,"codes":[null]}
        ]})],
        &format!(
            "SELECT list(struct_pack(id := id, codes := list_transform(items, lambda i: i.code))) AS batches FROM {source}"
        ),
        Some("batches"),
    );
    let rows = database.run("Batch").unwrap();
    check(
        &database,
        &format!("{packed} | expand batches as b {{ ...b }}"),
        rows,
        &format!("SELECT * FROM {source}"),
    );
    check(
        &database,
        "Batch { active } as Flags
         Flags [f] | stats { flags: collect(f) }
         | expand flags as flag { ...flag }",
        vec![
            json!({"active":true}),
            json!({"active":true}),
            json!({"active":false}),
            json!({"active":null}),
        ],
        &format!("SELECT active FROM {source}"),
    );
}

#[test]
fn expand_removes_one_list_level_while_flatten_keeps_a_null_inner_list_position() {
    let folder = examples().with_file_name("collections");
    let database = Database::open_folder(&folder).unwrap();
    let source = format!("read_json_auto({})", quote(&folder.join("Batch.json")));
    let lists = "Batch | stats { codes: collect(items.code) }";
    let once = format!("{lists} | expand codes as entry");
    check(
        &database,
        &format!("{once} {{ entry }}"),
        vec![
            json!({"entry":["B","A","A",null]}),
            json!({"entry":[]}),
            json!({"entry":null}),
            json!({"entry":[null]}),
        ],
        &format!("SELECT list_transform(items, lambda i: i.code) AS entry FROM {source}"),
    );
    check(
        &database,
        &format!("{once} | expand entry as code {{ code }}"),
        vec![
            json!({"code":"A"}),
            json!({"code":"A"}),
            json!({"code":"B"}),
            json!({"code":null}),
            json!({"code":null}),
        ],
        &format!("SELECT i.code AS code FROM {source} CROSS JOIN UNNEST(items) u(i)"),
    );
    check_result(
        &database,
        &format!("{lists} {{ codes: flatten(codes) }}"),
        vec![json!({"codes":["B","A","A",null,null,null]})],
        &format!(
            "SELECT flatten(list(coalesce(list_transform(items, lambda i: i.code), [NULL]))) AS codes FROM {source}"
        ),
        Some("codes"),
    );
}

#[test]
fn expand_then_collect_retains_duplicates_and_only_nonempty_groups() {
    let folder = examples().with_file_name("collections");
    let database = Database::open_folder(&folder).unwrap();
    let source = format!("read_json_auto({})", quote(&folder.join("Batch.json")));
    let expanded = "Batch | expand items as i";
    let rows = vec![
        json!({"id":1,"code":"B"}),
        json!({"id":1,"code":"A"}),
        json!({"id":1,"code":"A"}),
        json!({"id":1,"code":null}),
        json!({"id":4,"code":null}),
    ];
    let direct = format!("SELECT id, i.code AS code FROM {source} CROSS JOIN UNNEST(items) u(i)");
    check(
        &database,
        &format!("{expanded} {{ id, code: i.code }}"),
        rows.clone(),
        &direct,
    );
    let grouped = format!("{expanded} | group by id {{ codes: collect(i.code) }}");
    check_result(
        &database,
        &grouped,
        vec![
            json!({"id":1,"codes":["A","A","B",null]}),
            json!({"id":4,"codes":[null]}),
        ],
        &format!(
            "SELECT id, list(i.code) AS codes
            FROM {source} CROSS JOIN UNNEST(items) u(i) GROUP BY id"
        ),
        Some("codes"),
    );
    check(
        &database,
        &format!("{grouped} | expand codes as code {{ id, code }}"),
        rows,
        &direct,
    );
    check(
        &database,
        &format!("{expanded} | filter i.qty == 1 {{ id, code: i.code }}"),
        vec![json!({"id":1,"code":"A"}); 2],
        &format!("{direct} WHERE i.qty = 1"),
    );
}

#[test]
fn collect_skips_sorting_and_returns_an_empty_list_for_empty_input() {
    let folder = examples().with_file_name("collections");
    let database = Database::open_folder(&folder).unwrap();
    let source = format!("read_json_auto({})", quote(&folder.join("Batch.json")));
    let query = "Batch | expand items as i | group by id { codes: collect(i.code) }";
    let plan = database.plan(query).unwrap();
    assert!(!database.sql(&plan).unwrap().contains("ORDER BY"));
    check(
        &database,
        "Batch | filter false | stats { ids: collect(id) }",
        vec![json!({"ids":[]})],
        &format!("SELECT coalesce(list(id), []) AS ids FROM {source} WHERE false"),
    );
}

#[test]
fn a_list_field_and_a_join_source_can_share_a_name() {
    let database = Database::open_folder(examples()).unwrap();
    let query = "Order { id, Product: lineItems } as Local
        Local | expand Product as i
        | join Product [p] on i.sku == p.sku
        { id, sku: i.sku, stock: p.stock } | order by sku asc, stock desc";
    let direct = format!(
        "SELECT o.id, i.sku, p.stock FROM read_json_auto({}) o
         CROSS JOIN UNNEST(o.lineItems) u(i) JOIN read_csv_auto({}) p ON i.sku = p.sku
         ORDER BY i.sku ASC, p.stock DESC",
        quote(&examples().join("Order.json")),
        quote(&examples().join("Product.csv"))
    );
    let expected = vec![
        json!({"id":"O1","sku":"A","stock":10}),
        json!({"id":"O1","sku":"A","stock":3}),
        json!({"id":"O1","sku":"B","stock":0}),
    ];
    assert_eq!(database.run(query).unwrap(), expected);
    assert_eq!(
        sql_rows(&Connection::open_in_memory().unwrap(), &direct),
        expected
    );
    check(
        &database,
        "Order { id, Product: lineItems } as Local Local { id, items: (Product { sku }) }",
        vec![
            json!({"id":"O1","items":[{"sku":"A"},{"sku":"B"}]}),
            json!({"id":"O2","items":[]}),
        ],
        &format!(
            "SELECT id, list_transform(lineItems, lambda i: struct_pack(sku := i.sku)) AS items
                  FROM read_json_auto({})",
            quote(&examples().join("Order.json"))
        ),
    );
    database
        .plan("Order { items: (Product { sku }) }")
        .unwrap_err();
}

#[test]
fn nested_queries_collect_records_and_extract_one_per_parent() {
    let source = format!("read_json_auto({})", quote(&examples().join("Order.json")));
    check(
        &Database::open_folder(examples()).unwrap(),
        include_str!("../examples/nested.santaql"),
        vec![
            json!({"id":"O1","firstSku":"A","items":[{"sku":"A","qty":5},{"sku":"B","qty":1}],
                   "largest":{"sku":"A","qty":5},"itemCount":2}),
            json!({"id":"O2","firstSku":null,"items":[],"largest":null,"itemCount":0}),
        ],
        &format!(
            "SELECT id, lineItems[1].sku AS firstSku,
            ARRAY(SELECT struct_pack(sku := i.sku, qty := i.qty)
                  FROM unnest(o.lineItems) u(i) ORDER BY i.sku) AS items,
            (SELECT struct_pack(sku := i.sku, qty := i.qty) FROM unnest(o.lineItems) u(i)
             ORDER BY i.qty DESC, i.sku LIMIT 1) AS largest,
            len(lineItems) AS itemCount FROM {source} o"
        ),
    );
}

#[test]
fn list_indices_preserve_nested_positions_and_return_null_when_absent() {
    let folder = examples().with_file_name("mixed");
    check(
        &Database::open_folder(&folder).unwrap(),
        "Orders { id, first: items[0].sku, second: items [1].sku,
                  shipment: items[0].shipments[1].qty, viaDot: items.shipments.qty[0][1],
                  absent: items[100], literal: [1, null, 3][0] }",
        vec![
            json!({"id":"O1","first":"A","second":"B","shipment":1,"viaDot":1,"absent":null,"literal":1}),
            json!({"id":"O2","first":"A","second":"X","shipment":null,"viaDot":null,"absent":null,"literal":1}),
            json!({"id":"O3","first":null,"second":null,"shipment":null,"viaDot":null,"absent":null,"literal":1}),
            json!({"id":"O4","first":null,"second":null,"shipment":null,"viaDot":null,"absent":null,"literal":1}),
            json!({"id":"O5","first":null,"second":null,"shipment":null,"viaDot":null,"absent":null,"literal":1}),
        ],
        &format!(
            "SELECT id, items[1].sku AS first, items[2].sku AS second,
            items[1].shipments[2].qty AS shipment, items[1].shipments[2].qty AS viaDot,
            items[101] AS absent, 1 AS literal FROM read_parquet({})",
            quote(&folder.join("Orders.parquet"))
        ),
    );
}

#[test]
fn collect_resolves_the_relation_even_when_a_local_list_shares_its_name() {
    let db = Database::open_folder(examples()).unwrap();
    let query = "Order { id, Product: lineItems } as Local
        Local { id, local: Product.sku, external: collect(Product { sku } | order by sku).sku }
        | order by id";
    assert_eq!(
        db.run(query).unwrap(),
        [
            json!({"id":"O1","local":["A","B"],"external":["A","A","B","C"]}),
            json!({"id":"O2","local":[],"external":["A","A","B","C"]}),
        ]
    );
}

#[test]
fn collection_inside_a_list_map_preserves_outer_aliases_nulls_and_duplicates() {
    let temp = TempDir::new();
    fs::copy(
        examples().with_file_name("collections/Batch.json"),
        temp.0.join("Batch.json"),
    )
    .unwrap();
    fs::copy(examples().join("Product.csv"), temp.0.join("Product.csv")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let query = "Batch [b] { id, items [i] {
        code, best: collect(Product | filter sku == i.code and boolean(active)
                            | order by stock desc | limit 1 { stock, parent: b.id })[0]
    } } | order by id";
    assert_eq!(
        db.run(query).unwrap(),
        [
            json!({"id":1,"items":[{"code":"B","best":null},
              {"code":"A","best":{"stock":10,"parent":1}},
              {"code":"A","best":{"stock":10,"parent":1}},null]}),
            json!({"id":2,"items":[]}),
            json!({"id":3,"items":null}),
            json!({"id":4,"items":[null]}),
        ]
    );
}

#[test]
fn nested_queries_respect_skipped_branches_and_null_receivers() {
    let db = Database::open_folder(examples()).unwrap();
    let query = "Order | filter customer is null {
        customer { x: collect(Product { n: 1 / stock }) },
        a: false and length(collect(Product { n: 1 / stock })) > 0,
        b: true or length(collect(Product { n: 1 / stock })) > 0
    }";
    assert_eq!(
        db.run(query).unwrap(),
        [json!({"customer":null,"a":false,"b":true})]
    );
    let err = db
        .run("Order { a: null and length(collect(Product { n: 1 / stock })) > 0 }")
        .unwrap_err();
    assert!(err.to_string().contains("division by zero"), "{err}");
}

#[test]
fn total_nested_collect_uses_an_equi_join_and_limits_parents_before_collecting() {
    let temp = TempDir::new();
    let hotels = temp.0.join("Hotel.parquet");
    let bookings = temp.0.join("Booking.parquet");
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(&format!(
        "COPY (SELECT * FROM (VALUES (11,1), (12,1), (21,2), (31,NULL), (41,4)) AS h(rowId, hotelId)) TO {} (FORMAT PARQUET);
         COPY (SELECT * FROM (VALUES (1,2,2,true), (1,1,4,true), (1,1,4,true), (1,3,0,false),
               (2,6,0,true), (NULL,4,0,true)) AS b(hotelId, bookingId, nights, confirmed)) TO {} (FORMAT PARQUET);",
        quote(&hotels), quote(&bookings),
    )).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let query =
        "Hotel [h] { rowId, stays: collect(Booking | filter hotelId == h.hotelId and confirmed
        { bookingId, nights } | order by bookingId) } | order by rowId";
    let direct = format!(
        "WITH grouped AS (SELECT hotelId, list(struct_pack(bookingId := bookingId, nights := nights)
             ORDER BY bookingId, nights) AS stays FROM read_parquet({}) WHERE confirmed GROUP BY hotelId)
         SELECT h.rowId, coalesce(g.stays, []) AS stays FROM read_parquet({}) h
         LEFT JOIN grouped g ON h.hotelId=g.hotelId ORDER BY h.rowId",
        quote(&bookings), quote(&hotels),
    );
    assert_eq!(db.run(query).unwrap(), sql_rows(&connection, &direct));
    let plan = db.plan(query).unwrap();
    let (json, count) = db.execute_json(&plan).unwrap();
    assert_eq!(count, 5);
    assert_eq!(
        json,
        serde_json::to_string_pretty(&db.execute(&plan).unwrap()).unwrap()
    );
    let lowered = db.sql(&plan).unwrap();
    let explain: String = connection
        .query_row(&format!("EXPLAIN (FORMAT JSON) {lowered}"), [], |row| {
            row.get(1)
        })
        .unwrap();
    assert!(
        explain.contains("GROUP_BY") && !explain.contains("BLOCKWISE_NL_JOIN"),
        "{explain}"
    );

    let limited =
        "Hotel [h] { rowId, first: collect(Booking | filter hotelId == h.hotelId and confirmed
        { bookingId } | order by bookingId | limit 1)[0] } | limit 1";
    let plan = db.plan(limited).unwrap();
    let sql = db.sql(&plan).unwrap();
    assert!(sql.contains("LIMIT 1) AS santa_row_0"), "{sql}");
    let rows = db.execute(&plan).unwrap();
    assert_eq!(rows.len(), 1);
    let expected = match rows[0]["rowId"].as_i64().unwrap() {
        11 | 12 => json!({"bookingId":1}),
        21 => json!({"bookingId":6}),
        31 | 41 => Value::Null,
        row => panic!("unexpected hotel {row}"),
    };
    assert_eq!(rows[0]["first"], expected);

    // The second hotel has a matching zero-night booking. A trailing limit
    // must still evaluate the earlier fallible projection.
    let fallible =
        "Hotel [h] { rowId, stays: collect(Booking | filter hotelId == h.hotelId and confirmed
        { ratio: 1 / nights }) } | limit 1";
    let error = db.run(fallible).unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
    let cli = std::process::Command::new(env!("CARGO_BIN_EXE_santaql"))
        .arg(&temp.0)
        .args(["-q", fallible])
        .output()
        .unwrap();
    assert!(!cli.status.success());
    assert!(cli.stdout.is_empty(), "failed query wrote partial JSON");
    fs::write(
        temp.0.join("Invalid.csv"),
        "hotelId,amount\n999,0.30000000000000004\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db
        .run("Hotel [h] { stays: collect(Invalid | filter hotelId == h.hotelId { amount }) }")
        .unwrap_err();
    assert!(error.to_string().contains("without loss"), "{error}");
}

#[test]
fn ordered_collect_preserves_every_list_order_for_ten_thousand_parents() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
        "COPY (SELECT id FROM range(10000) AS h(id)) TO {} (FORMAT PARQUET, ROW_GROUP_SIZE 8192);
         COPY (SELECT id, id % 10000 AS hotelId, id % 5 + 1 AS nights
               FROM (SELECT i * 15485863 % 1000000 AS id FROM range(1000000) AS t(i)))
         TO {} (FORMAT PARQUET, ROW_GROUP_SIZE 8192);
         SET disabled_optimizers = 'cte_filter_pusher';",
        quote(&temp.0.join("Hotel.parquet")), quote(&temp.0.join("Booking.parquet")),
    ))
        .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (order, direction, booking_count) in [
        ("id", "ASC", 1_000_000),
        ("id desc | limit 3", "DESC", 30_000),
    ] {
        let query = format!(
            "Hotel [h] {{ id, bookings: collect(Booking | filter hotelId == h.id {{ id, nights }} | order by {order}) }} | order by id"
        );
        let sql = db.sql(&db.plan(&query).unwrap()).unwrap();
        let check = format!(
            "SELECT count(*) AS hotels, sum(len(bookings)) AS bookings,
                    count(*) FILTER (WHERE ids <> list_sort(ids, '{direction}')) AS misordered
             FROM (SELECT bookings, list_transform(bookings, lambda booking: booking.id) AS ids FROM ({sql}))"
        );
        assert_eq!(
            sql_rows(&connection, &check),
            [json!({"hotels":10000,"bookings":booking_count,"misordered":0})]
        );
    }
}

#[test]
fn named_relation_collects_whole_rows_and_expands_back_into_a_bag() {
    let database = Database::open_folder(examples()).unwrap();
    let source = format!("read_csv_auto({})", quote(&examples().join("Product.csv")));
    let query = "Product [p] | stats { products: collect(p) } as Packed Packed | expand products as product { ...product }";
    let direct =
        format!("SELECT unnest(item) FROM (SELECT unnest(list(p)) AS item FROM {source} p)");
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
    let plan = cli(Some("--plan"));
    assert!(plan.starts_with("Project %0\n"));
    assert!(plan.contains("customerName = %0.customer.name"));
    assert!(plan.contains("Result: Bag<{id: String, customerName: String,"));
    assert!(!plan.contains('?'));
    let sql = cli(Some("--sql"));
    assert!(sql.contains("AS MATERIALIZED") && sql.contains("list_transform"));
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
}

#[test]
fn cli_scan_prints_each_relation_and_its_nested_schema() {
    use std::process::Command;
    let temp = TempDir::new();
    fs::write(temp.0.join("Booking.csv"), "id,nights\nB1,2\nB2,3\n").unwrap();
    fs::write(temp.0.join("Room rates.json"), "[]").unwrap();
    fs::write(
        temp.0.join("Room rates.schema.json"),
        r#"{"address":{"city":"String"},"room.groups":[[{"nightly":"Decimal"}]]}"#,
    )
    .unwrap();

    let binary = env!("CARGO_BIN_EXE_santaql");
    let scan = Command::new(binary)
        .arg(&temp.0)
        .arg("--scan")
        .output()
        .unwrap();
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    assert!(scan.stderr.is_empty());
    assert_eq!(
        String::from_utf8(scan.stdout).unwrap(),
        "Booking: Bag<{
  id: String
  nights: Integer
}>

`Room rates`: Bag<{
  address: {
    city: String
  }
  `room.groups`: List<List<{
    nightly: Decimal
  }>>
}>
"
    );

    for (args, message) in [
        (&["--scan", "-q", "Booking"][..], "no query"),
        (&["--scan", "--plan"][..], "choose exactly one output mode"),
    ] {
        let invalid = Command::new(binary)
            .arg(&temp.0)
            .args(args)
            .output()
            .unwrap();
        assert!(!invalid.status.success());
        assert!(invalid.stdout.is_empty());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains(message));
    }
}

#[test]
fn cli_two_paths_print_only_json_unless_plan_is_requested() {
    use std::process::Command;
    let binary = env!("CARGO_BIN_EXE_santaql");
    let query = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/order.santaql");
    let output = Command::new(binary)
        .arg(examples())
        .arg(&query)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        bag(rows),
        bag(serde_json::from_str(include_str!("fixtures/order-result.json")).unwrap())
    );
    let plan = Command::new(binary)
        .arg(examples())
        .arg("--plan")
        .arg(&query)
        .output()
        .unwrap();
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(String::from_utf8_lossy(&plan.stdout).starts_with("Project %0\n"));
    let version = Command::new(binary).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("santaql ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn cli_positional_data_directory_accepts_a_multiline_inline_document() {
    use std::process::Command;
    let run = |query| {
        Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(examples())
            .args(["-q", query])
            .output()
            .unwrap()
    };
    let inline = run(
        "Product | filter active as Active Active { sku, stock } | order by stock desc | limit 1",
    );
    let multiline = run(
        "Product | filter active as Active\nActive { sku, stock }\n| order by stock desc\n| limit 1",
    );
    assert!(
        inline.status.success(),
        "{}",
        String::from_utf8_lossy(&inline.stderr)
    );
    assert!(
        multiline.status.success(),
        "{}",
        String::from_utf8_lossy(&multiline.stderr)
    );
    assert_eq!(inline.stdout, multiline.stdout);
    assert!(inline.stderr.is_empty());
    assert!(multiline.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&inline.stdout).unwrap(),
        json!([{"sku": "A", "stock": 10}]),
    );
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
fn csv_decimal_import_checks_original_precision() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Exact.csv"),
        "id,reading\nA,1234567890123456.123456789\nB,1000e-12\nC,0.1000000000\n",
    )
    .unwrap();
    for (name, value) in [
        ("Tiny", "1e-12"),
        ("Fraction", "1.23456789012"),
        ("Huge", "1e30"),
        ("Nan", "NaN"),
        ("Infinity", "Infinity"),
    ] {
        fs::write(
            temp.0.join(format!("{name}.csv")),
            format!("id,reading\nA,{value}\n"),
        )
        .unwrap();
    }
    let database = Database::open_folder(&temp.0).unwrap();
    let actual = database.run("Exact { id, reading } | order by id").unwrap();
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"id":"A","reading":1234567890123456.123456789},{"id":"B","reading":0.000000001},{"id":"C","reading":0.100000000}]"#,
    ).unwrap();
    assert_eq!(actual, expected);
    for name in ["Nan", "Infinity"] {
        assert_eq!(
            database.run(&format!("{name} {{ reading }}")).unwrap(),
            [json!({ "reading": if name == "Nan" { "NaN" } else { name } })]
        );
    }
    for name in ["Tiny", "Fraction", "Huge"] {
        let error = database.run(&format!("{name} {{ reading }}")).unwrap_err();
        assert!(
            error.to_string().contains(&format!(
                "{name}.reading: value cannot be represented without loss as Decimal(38,9)"
            )),
            "{error}"
        );
    }
}

#[test]
fn csv_infers_zero_padded_identifiers_as_strings() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Codes.csv"),
        "\u{feff}id,zip,product,account,amount\n1,00501,00042,000000001234,1234567890123456.123456789\n2,501,42,1234,0.125\n",
    ).unwrap();
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"id":1,"zip":"00501","product":"00042","account":"000000001234","amount":1234567890123456.123456789},{"id":2,"zip":"501","product":"42","account":"1234","amount":0.125000000}]"#,
    ).unwrap();
    for sample in [None, Some(1)] {
        let database = Database::open_folder_with_sample(&temp.0, sample).unwrap();
        let schema = &database.catalog()["Codes"];
        assert_eq!(
            schema
                .iter()
                .map(|field| format!("{:#}", field.ty))
                .collect::<Vec<_>>(),
            ["Integer", "String", "String", "String", "Decimal"]
        );
        assert_eq!(database.run("Codes | order by id").unwrap(), expected);
    }
}

#[test]
fn sum_diagnostic_names_the_inferred_type_for_an_empty_csv() {
    let temp = TempDir::new();
    fs::write(temp.0.join("Empty.csv"), "amount\n").unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let error = database
        .plan("Empty | stats { total: sum(amount) }")
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("sum requires a numeric argument, found String"),
        "{error}"
    );
}

#[test]
fn sampled_or_replaced_csv_reports_missed_padding_before_numeric_conversion() {
    use std::fmt::Write as _;

    let temp = TempDir::new();
    let path = temp.0.join("Codes.csv");
    let mut contents = String::from("id,zip,product\n");
    for id in 1..=12000 {
        writeln!(&mut contents, "{id},501,42.5").unwrap();
    }
    fs::write(&path, &contents).unwrap();
    let loaded = Database::open_folder(&temp.0).unwrap();
    contents.push_str("12001,00501,00042.5\n");
    fs::write(&path, &contents).unwrap();
    let sampled = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
    for database in [&loaded, &sampled] {
        let error = database.run("Codes { zip }").unwrap_err();
        assert!(
            error.to_string().contains("CSV value has leading zeros"),
            "{error}"
        );
    }

    fs::write(
        temp.0.join("Codes.schema.json"),
        r#"{"zip":"String","product":"String"}"#,
    )
    .unwrap();
    let declared = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
    assert_eq!(
        declared
            .run("Codes | filter id == 12001 { zip, product }")
            .unwrap(),
        [json!({"zip":"00501", "product":"00042.5"})]
    );
}

#[test]
fn csv_sidecar_overrides_only_declared_columns_in_batch_and_interactive_loads() {
    let temp = TempDir::new();
    let data = temp.0.join("Measurements.csv");
    let sidecar = temp.0.join("Measurements.schema.json");
    fs::write(&data, "id,reading,amount\n1,0.30000000000000004,1234567890123456.123456789\n2,1e-12,0.125\n3,NaN,\n").unwrap();
    fs::write(&sidecar, r#"{"reading":"Float"}"#).unwrap();

    let batch = Database::open_folder(&temp.0).unwrap();
    let mut interactive = Database::new().unwrap();
    interactive
        .register_sampled_file("Measurements", &data)
        .unwrap();
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"id":1,"reading":0.30000000000000004,"amount":1234567890123456.123456789},{"id":2,"reading":1e-12,"amount":0.125000000},{"id":3,"reading":"NaN","amount":null}]"#,
    ).unwrap();
    for database in [&batch, &interactive] {
        let schema = &database.catalog()["Measurements"];
        assert_eq!(
            schema
                .iter()
                .map(|field| format!("{:#}", field.ty))
                .collect::<Vec<_>>(),
            ["Integer", "Float", "Decimal"]
        );
        assert_eq!(
            database
                .run("Measurements { id, reading, amount } | order by id")
                .unwrap(),
            expected
        );
        assert_eq!(
            database.run("Measurements { id } | order by id").unwrap(),
            [json!({"id":1}), json!({"id":2}), json!({"id":3})]
        );
    }

    for (declaration, message) in [
        (r#"{"missing":"Float"}"#, "unknown CSV column"),
        (r#"{"reading":["Float"]}"#, "requires a scalar type"),
    ] {
        fs::write(&sidecar, declaration).unwrap();
        let error = Database::open_folder(&temp.0)
            .err()
            .expect("expected a sidecar error");
        assert!(
            error.to_string().contains("Measurements.schema.json")
                && error.to_string().contains(message),
            "{error}"
        );
    }
}

#[test]
fn parquet_floats_keep_binary_values_and_nested_nulls() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    let path = temp.0.join("Measurements.parquet");
    connection.execute_batch(&format!(
        "COPY (SELECT 1 AS id, 0.1::DOUBLE + 0.2::DOUBLE AS reading,
            [{{reading: 1e-12::DOUBLE}}, NULL, {{reading: 1e30::DOUBLE}}, {{reading: NULL}}] AS readings,
            NULL::DOUBLE[] AS absent, 0.1::FLOAT AS single,
            ['NaN'::DOUBLE, 'Infinity'::DOUBLE, '-Infinity'::DOUBLE, NULL, 1.25::DOUBLE] AS special
         ) TO {} (FORMAT PARQUET)",
        quote(&path),
    )).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let rows = database
        .run("Measurements { id, reading, readings, absent, single, special }")
        .unwrap();
    let expected: Vec<Value> = serde_json::from_str(
        r#"[{"id":1,"reading":0.30000000000000004,"readings":[{"reading":1e-12},null,{"reading":1e30},{"reading":null}],"absent":null,"single":0.1,"special":["NaN","Infinity","-Infinity",null,1.25]}]"#,
    ).unwrap();
    assert_eq!(rows, expected);

    assert_eq!(
        database.run("Measurements { id }").unwrap(),
        [json!({"id":1})]
    );
    let source = format!("read_parquet({})", quote(&path));
    let query = "Measurements | filter reading < float('0.4') { plus: reading + 1, half: reading / 2, exact: decimal(float('0.125')) }";
    let direct = format!(
        "SELECT reading + 1 AS plus, reading / 2 AS half, 0.125::DECIMAL(38,9) AS exact FROM {source} WHERE reading < 0.4::DOUBLE"
    );
    assert_eq!(database.run(query).unwrap(), sql_rows(&connection, &direct));
    let plan = database
        .plan("Measurements | stats { mean: avg(reading), total: sum(reading), low: min(reading) }")
        .unwrap();
    assert!(
        plan.schema
            .iter()
            .all(|field| field.ty.kind == santaql::plan::Kind::Float)
    );
    assert_eq!(
        database.execute(&plan).unwrap(),
        sql_rows(
            &connection,
            &format!(
                "SELECT avg(reading) AS mean, sum(reading) AS total, min(reading) AS low FROM {source}"
            )
        )
    );
    assert!(
        database
            .run("Measurements { bad: decimal(reading) }")
            .unwrap_err()
            .to_string()
            .contains("without loss")
    );
    assert!(
        database
            .run("Measurements { bad: reading / 0 }")
            .unwrap_err()
            .to_string()
            .contains("division by zero")
    );
    assert!(
        database
            .plan("Measurements { invalid: reading // 1 }")
            .is_err()
    );
}

#[test]
fn parquet_decimal_import_keeps_its_exactness_check() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    for (name, number) in [
        ("Exact", "1.123456789000::DECIMAL(20,12)"),
        ("Wide", "99.9999999999::DECIMAL(12,10)"),
    ] {
        connection
            .execute_batch(&format!(
                "COPY (SELECT [{{reading: {number}}}, NULL] AS readings) TO {} (FORMAT PARQUET)",
                quote(&temp.0.join(format!("{name}.parquet"))),
            ))
            .unwrap();
    }
    let database = Database::open_folder(&temp.0).unwrap();
    let expected: Vec<Value> =
        serde_json::from_str(r#"[{"readings":[{"reading":1.123456789},null]}]"#).unwrap();
    assert_eq!(database.run("Exact { readings }").unwrap(), expected);
    let error = database.run("Wide { readings }").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Wide.readings[].reading: value cannot be represented without loss"),
        "{error}"
    );
}

#[test]
fn parquet_dates_and_timestamps_match_duckdb_and_allow_mixed_folders() {
    let temp = TempDir::new();
    fs::write(temp.0.join("Other.csv"), "id,name\n1,first\n").unwrap();
    let path = temp.0.join("Events.parquet");
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(&format!(
        "COPY (SELECT * FROM (VALUES
            (1, DATE '2026-12-28', TIMESTAMP '2500-01-01 00:00:00.123456', TIMESTAMP_NS '2026-12-28 12:30:00.123456789', TIMESTAMPTZ '2026-12-28 12:30:00+00'),
            (2, DATE '2026-12-29', TIMESTAMP '2026-12-29 00:00:00', TIMESTAMP_NS '2026-12-28 12:30:00.123456790', TIMESTAMPTZ '2026-12-29 12:30:00+00'),
            (3, NULL, NULL, NULL, NULL)
         ) AS t(id, day, captured, precise, instant)) TO {} (FORMAT PARQUET)",
        quote(&path),
    )).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let source = format!("read_parquet({})", quote(&path));
    assert_eq!(
        database.run("Other { name }").unwrap(),
        [json!({"name":"first"})]
    );
    let schema = &database.catalog()["Events"];
    assert_eq!(
        schema
            .iter()
            .map(|field| format!("{:#}", field.ty))
            .collect::<Vec<_>>(),
        [
            "Integer",
            "Date",
            "Timestamp",
            "Timestamp(ns)",
            "TimestampTZ"
        ]
    );
    assert_eq!(
        database.run("Events | order by id").unwrap(),
        sql_rows(&connection, &format!("SELECT * FROM {source} ORDER BY id"))
    );
    let filtered = "Events | filter day >= date('2026-12-28') and precise < timestamp_ns('2026-12-28 12:30:00.123456790') { id, captured, precise, instant }";
    let direct = format!(
        "SELECT id, captured, precise, instant FROM {source} WHERE day >= DATE '2026-12-28' AND precise < TIMESTAMP_NS '2026-12-28 12:30:00.123456790'"
    );
    assert_eq!(
        database.run(filtered).unwrap(),
        sql_rows(&connection, &direct)
    );
    let aggregates =
        "Events | stats { latest: max(captured), earliest: min(day), instant: min(instant) }";
    let direct = format!(
        "SELECT max(captured) AS latest, min(day) AS earliest, min(instant) AS instant FROM {source}"
    );
    assert_eq!(
        database.run(aggregates).unwrap(),
        sql_rows(&connection, &direct)
    );
    assert_eq!(
        database
            .run("Events | filter instant == timestamp_tz('2026-12-28 12:30:00+00') { id }")
            .unwrap(),
        [json!({"id":1})]
    );
    assert!(
        database
            .plan("Events | filter day == '2026-12-28'")
            .is_err()
    );
    assert!(
        database
            .plan("Events | filter instant == captured")
            .is_err()
    );
}

#[test]
fn json_schema_can_opt_into_float_and_temporal_types() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Events.json"),
        r#"[{"reading":1e-12,"day":"2026-12-29","time":"2026-12-29T12:34:56"}]"#,
    )
    .unwrap();
    fs::write(
        temp.0.join("Events.schema.json"),
        r#"{"reading":"Float","day":"Date","time":"Timestamp"}"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let rows = database.run("Events { day, reading, time }").unwrap();
    assert_eq!(rows[0]["reading"].as_f64(), Some(1e-12));
    assert_eq!(rows[0]["day"], "2026-12-29");
    assert!(rows[0]["time"].as_str().unwrap().contains("12:34:56"));
}

#[test]
fn json_infers_float_for_numbers_outside_decimal_precision() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Readings.json"),
        r#"[{"reading":1e-12,"exact":1000e-12},{"reading":1,"exact":0.01}]"#,
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let schema = &database.catalog()["Readings"];
    assert_eq!(schema[0].ty.kind, santaql::plan::Kind::Decimal);
    assert_eq!(schema[1].ty.kind, santaql::plan::Kind::Float);
    let rows = database.run("Readings | order by reading").unwrap();
    assert_eq!(rows[0]["reading"].as_f64(), Some(1e-12));
    assert_eq!(rows[1]["reading"].as_f64(), Some(1.0));
    let exact: Value = serde_json::from_str("0.000000001").unwrap();
    assert_eq!(rows[0]["exact"], exact);
}

#[test]
fn native_parquet_scan_pushes_down_filters_without_skipping_projection_errors() {
    let temp = TempDir::new();
    let path = temp.0.join("Data.parquet");
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(&format!(
        "COPY (SELECT id, md5(id::VARCHAR) AS payload, id::INTEGER AS small, id::DOUBLE / 8 AS reading, DATE '2026-12-29' AS day, TIMESTAMP '2026-12-29 12:34:56' AS stamp FROM range(0, 10000) AS t(id)) TO {} (FORMAT PARQUET)",
        quote(&path),
    )).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    connection
        .execute_batch("SET disabled_optimizers = 'cte_filter_pusher'")
        .unwrap();
    for (predicate, threshold, rows, unused) in [
        ("id >= 9990", "9990", 10, "reading"),
        ("reading >= 1249.75", "1249.75", 2, "id"),
    ] {
        let query = format!("Data | filter {predicate} | stats {{ rows: count() }}");
        let plan = database.plan(&query).unwrap();
        assert_eq!(database.execute(&plan).unwrap(), [json!({"rows":rows})]);
        let sql = database.sql(&plan).unwrap();
        let explain: String = connection
            .query_row(&format!("EXPLAIN (FORMAT JSON) {sql}"), [], |row| {
                row.get(1)
            })
            .unwrap();
        assert!(
            explain.contains("READ_PARQUET")
                && explain.contains("\"Filters\"")
                && explain.contains(threshold),
            "{explain}"
        );
        for name in ["payload", "small", "day", "stamp", unused] {
            assert!(!explain.contains(&format!("\"{name}\"")), "{explain}");
        }
    }

    let error = database
        .run("Data { id, ratio: 1 / id } | filter id > 0 { ratio }")
        .unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
    let result = database
        .run("Data | filter id == 1 { ratio: 1 / id }")
        .unwrap();
    let expected: Vec<Value> = serde_json::from_str(r#"[{"ratio":1.000000000}]"#).unwrap();
    assert_eq!(result, expected);
}

#[test]
fn parquet_boolean_filters_push_down_simple_comparisons_and_preserve_short_circuit_errors() {
    let temp = TempDir::new();
    let path = temp.0.join("Data.parquet");
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "COPY (SELECT id, CASE WHEN id % 2 = 0 THEN NULL ELSE id % 17 END AS k,
                      id::INTEGER AS narrow, id::DOUBLE / 8 AS reading
               FROM range(0, 10000) AS t(id)) TO {} (FORMAT PARQUET)",
            quote(&path),
        ))
        .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    connection
        .execute_batch("SET disabled_optimizers = 'cte_filter_pusher'")
        .unwrap();
    for (predicate, direct, scan_filters) in [
        (
            "id >= 9900 and (id < 9990 and k == 5)",
            "id >= 9900 AND id < 9990 AND k = 5",
            &["id>=9900", "id<9990", "k=5"][..],
        ),
        (
            "id == 5 or id == 7",
            "id = 5 OR id = 7",
            &["id=5", "id=7"][..],
        ),
        (
            "k == 5 or id == 0 and id < 3",
            "k = 5 OR (id = 0 AND id < 3)",
            &[][..],
        ),
    ] {
        let query = format!("Data | filter {predicate} | stats {{ rows: count() }}");
        let direct = format!(
            "SELECT count(*) AS rows FROM read_parquet({}) WHERE {direct}",
            quote(&path)
        );
        assert_eq!(
            database.run(&query).unwrap(),
            sql_rows(&connection, &direct)
        );
        let sql = database.sql(&database.plan(&query).unwrap()).unwrap();
        assert!(!sql.contains("list_transform"), "{sql}");
        let explain: String = connection
            .query_row(&format!("EXPLAIN (FORMAT JSON) {sql}"), [], |row| {
                row.get(1)
            })
            .unwrap();
        assert!(explain.contains("READ_PARQUET"), "{explain}");
        if !scan_filters.is_empty() {
            assert!(explain.contains("\"Filters\""), "{explain}");
            assert!(
                scan_filters.iter().all(|filter| explain.contains(filter)),
                "{explain}"
            );
        }
        assert!(
            !explain.contains("\"narrow\"") && !explain.contains("\"reading\""),
            "{explain}"
        );
    }

    for (predicate, count) in [
        ("id != 0 and 1 / id > 0", 9999),
        ("id == 0 or 1 / id > 0", 10000),
        ("id != 0 or id + 9223372036854775807 > 0", 10000),
    ] {
        let guarded = format!("Data | filter {predicate} | stats {{ rows: count() }}");
        assert_eq!(database.run(&guarded).unwrap(), [json!({"rows":count})]);
        assert!(
            database
                .sql(&database.plan(&guarded).unwrap())
                .unwrap()
                .contains("list_transform")
        );
    }
    for query in [
        "Data | filter 1 / id > 0 and id != 0",
        "Data | filter k == 5 and 1 / id > 0",
        "Data | filter 1 / id > 0 or id == 0",
        "Data | filter k == 5 or 1 / id > 0",
    ] {
        let error = database.run(query).unwrap_err();
        assert!(error.to_string().contains("division by zero"), "{error}");
    }
}

#[test]
fn parquet_filters_cross_safe_joins_and_projections_but_keep_fallible_joins() {
    let temp = TempDir::new();
    let data = temp.0.join("Data.parquet");
    let keys = temp.0.join("Keys.parquet");
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(&format!(
        "COPY (SELECT id, id % 10 AS link, md5(id::VARCHAR) AS payload FROM range(1000) AS t(id)) TO {} (FORMAT PARQUET);
         COPY (SELECT * FROM (VALUES (5::BIGINT, 'first'), (5::BIGINT, 'second')) AS t(link, label)) TO {} (FORMAT PARQUET);",
        quote(&data), quote(&keys),
    )).unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    connection
        .execute_batch("SET disabled_optimizers = 'cte_filter_pusher'")
        .unwrap();

    fn parquet_filter(nodes: &[Value], filter: &str) -> bool {
        nodes.iter().any(|node| {
            (node["name"]
                .as_str()
                .is_some_and(|name| name.trim() == "READ_PARQUET")
                && node["extra_info"]["Filters"].to_string().contains(filter))
                || node["children"]
                    .as_array()
                    .is_some_and(|children| parquet_filter(children, filter))
        })
    }

    for (query, direct, filter) in [
        (
            "Data [d] | join Keys [k] on d.link == k.link | filter id == 5 { id, label: k.label }",
            format!(
                "SELECT d.id, k.label FROM read_parquet({}) d JOIN read_parquet({}) k USING (link) WHERE d.id=5",
                quote(&data),
                quote(&keys)
            ),
            "id=5",
        ),
        (
            "Data [d] | left join Keys [k] on d.link == k.link | filter id == 6 { id, k }",
            format!(
                "SELECT d.id, CASE WHEN k.link IS NULL THEN NULL ELSE struct_pack(link := k.link, label := k.label) END AS k FROM read_parquet({}) d LEFT JOIN read_parquet({}) k USING (link) WHERE d.id=6",
                quote(&data),
                quote(&keys)
            ),
            "id=6",
        ),
        (
            "Data { renamed: id, link } | filter renamed == 5 { renamed }",
            format!(
                "SELECT id AS renamed FROM read_parquet({}) WHERE id=5",
                quote(&data)
            ),
            "id=5",
        ),
    ] {
        assert_eq!(
            bag(database.run(query).unwrap()),
            bag(sql_rows(&connection, &direct))
        );
        let lowered = database.sql(&database.plan(query).unwrap()).unwrap();
        let explain: String = connection
            .query_row(&format!("EXPLAIN (FORMAT JSON) {lowered}"), [], |row| {
                row.get(1)
            })
            .unwrap();
        let plan: Vec<Value> = serde_json::from_str(&explain).unwrap();
        assert!(
            parquet_filter(&plan, filter) && !explain.contains("payload"),
            "{explain}"
        );
    }

    let unsafe_join =
        "Data [d] | join Keys [k] on 1 / d.id > 0 and d.link == k.link | filter id == 5 { id }";
    let error = database.run(unsafe_join).unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
    let limited = database.plan("Data | limit 5").unwrap();
    assert_eq!(database.execute(&limited).unwrap().len(), 5);
    assert!(!database.sql(&limited).unwrap().contains("MATERIALIZED"));
}

#[test]
fn csv_execution_reuses_the_detected_dialect_and_schema() {
    let temp = TempDir::new();
    let path = temp.0.join("Quoted.csv");
    fs::write(
        &path,
        b"id;display name\r\n1;\"x;y\"\r\n2;O'Brien\r\n3;\"a\"\"b\"\r\n",
    )
    .unwrap();
    let database = Database::open_folder(&temp.0).unwrap();
    let query = "Quoted | order by id";
    let direct = format!(
        "SELECT * FROM read_csv_auto({}, header = true) ORDER BY id",
        quote(&path)
    );
    assert_eq!(
        database.run(query).unwrap(),
        sql_rows(&Connection::open_in_memory().unwrap(), &direct)
    );
    let sql = database.sql(&database.plan(query).unwrap()).unwrap();
    assert!(
        sql.contains("read_csv(") && sql.contains("auto_detect = false"),
        "{sql}"
    );

    fs::write(&path, b"display name;id\r\nchanged;42\r\n").unwrap();
    assert_eq!(
        database.run(query).unwrap(),
        [json!({"id":42,"display name":"changed"})]
    );
    let sql = database.sql(&database.plan(query).unwrap()).unwrap();
    assert!(sql.contains("read_csv_auto("), "{sql}");
}

#[test]
fn cli_schema_sampling_limits_inference_without_limiting_query_rows() {
    use std::process::Command;
    let temp = TempDir::new();
    fs::write(
        temp.0.join("Rows.jsonl"),
        "{\"id\":1}\n{\"id\":2,\"lateField\":true}\n",
    )
    .unwrap();
    fs::write(temp.0.join("Numbers.csv"), "quantity\n1\n2\n3\n").unwrap();
    let run = |options: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(options)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(run(&["--scan"]).contains("lateField"));
    assert!(!run(&["--sample-size", "1", "--scan"]).contains("lateField"));
    for (query, expected) in [
        ("Rows { id } | order by id", json!([{"id":1},{"id":2}])),
        (
            "Numbers | stats { total: sum(quantity) }",
            json!([{"total":6}]),
        ),
    ] {
        let result: Value =
            serde_json::from_str(&run(&["--sample-size", "1", "-q", query])).unwrap();
        assert_eq!(result, expected);
    }
}

#[test]
fn cli_warns_for_intermediate_sorts_and_keeps_terminal_and_list_sorts_quiet() {
    use std::process::Command;
    let temp = TempDir::new();
    fs::write(temp.0.join("Numbers.csv"), "id\n1\n2\n").unwrap();
    for (query, warned) in [
        ("Numbers | order by id desc { id }", true),
        ("Numbers | order by id desc", false),
        ("Numbers | order by id desc | limit 1", false),
        ("Numbers | order by id desc | limit 1 { id }", true),
        (
            "Numbers { ordered: collect(Numbers { id } | order by id) }",
            false,
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(["-q", query])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("intermediate order by"),
            warned,
            "{query}"
        );
    }
}

#[test]
fn batch_cli_warns_and_skips_unsupported_parquet_schemas() {
    use std::process::Command;
    let temp = TempDir::new();
    fs::write(temp.0.join("Good.csv"), "id\n42\n").unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for (name, value) in [
        ("MapData", "map(['one'], [1])"),
        ("ClockData", "TIME '12:34:56'"),
        ("BytesData", "'abc'::BLOB"),
    ] {
        connection
            .execute_batch(&format!(
                "COPY (SELECT {value} AS unsupported) TO {} (FORMAT PARQUET)",
                quote(&temp.0.join(format!("{name}.parquet"))),
            ))
            .unwrap();
    }
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(args)
            .output()
            .unwrap()
    };
    let result = run(&["-q", "Good { id }"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        json!([{"id":42}])
    );
    // A query opens only the files it names, and a scan opens all of them.
    assert!(result.stderr.is_empty());
    let catalog = run(&["--scan"]);
    let warnings = String::from_utf8_lossy(&catalog.stderr);
    for name in ["MapData.parquet", "ClockData.parquet", "BytesData.parquet"] {
        assert!(
            warnings
                .lines()
                .any(|line| line.contains("warning: skipped")
                    && line.contains(name)
                    && line.contains("unsupported file data type")),
            "{warnings}"
        );
    }
    assert!(catalog.status.success());
    let schema = String::from_utf8_lossy(&catalog.stdout);
    assert!(schema.contains("Good: Bag"));
    assert!(!schema.contains("MapData"));

    let unavailable = run(&["-q", "MapData"]);
    assert!(!unavailable.status.success());
    let diagnostics = String::from_utf8_lossy(&unavailable.stderr);
    assert!(
        diagnostics.contains("MapData.parquet") && diagnostics.contains("unknown relation"),
        "{diagnostics}"
    );
    assert!(Database::open_folder(&temp.0).is_err());

    fs::write(temp.0.join("MapData.csv"), "id\n1\n").unwrap();
    assert!(run(&["-q", "Good"]).status.success());
    let duplicate = run(&["-q", "MapData"]);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("duplicate source name"));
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

fn write_late_fraction_sources(folder: &Path) {
    let mut csv = String::from("id,x\n");
    let mut records = Vec::new();
    for id in 0..3000 {
        csv.push_str(&format!("{id},{id}\n"));
        records.push(json!({"id":id,"x":id}));
    }
    csv.push_str("3000,1.7\n");
    records.push(serde_json::from_str(r#"{"id":3000,"x":1.7,"late":true}"#).unwrap());
    fs::write(folder.join("C.csv"), csv).unwrap();
    fs::write(folder.join("J.json"), serde_json::to_vec(&records).unwrap()).unwrap();
}

#[test]
fn sampled_integer_conversions_reject_late_fractions_before_filtering() {
    use std::process::Command;

    let temp = TempDir::new();
    write_late_fraction_sources(&temp.0);
    for (table, filename) in [("C", "C.csv"), ("J", "J.json")] {
        let query = format!("{table} | filter x == 2 {{ id }}");
        for sample in ["100", "2048"] {
            let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
                .arg(&temp.0)
                .args(["--sample-size", sample, "-q", &query])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success()
                    && stderr.contains(&format!("{filename}: x"))
                    && stderr.contains("Integer")
                    && stderr.contains("full inference")
                    && stderr.contains("schema sidecar"),
                "{filename}, sample {sample}: {stderr}\n{}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
}

#[test]
fn full_inference_keeps_late_fractions_and_json_fields() {
    let temp = TempDir::new();
    write_late_fraction_sources(&temp.0);
    let db = Database::open_folder(&temp.0).unwrap();
    for table in ["C", "J"] {
        assert_eq!(
            db.run(&format!("{table} | filter x == 2 {{ id }}"))
                .unwrap(),
            [json!({"id":2})]
        );
    }
    assert_exact_rows(
        &db,
        "C | filter id == 3000",
        r#"[{"id":3000,"x":1.700000000}]"#,
    );
    assert_exact_rows(
        &db,
        "J | filter id == 3000",
        r#"[{"id":3000,"x":1.700000000,"late":true}]"#,
    );
}

fn assert_exact_rows(db: &Database, query: &str, expected: &str) {
    let expected: Vec<Value> = serde_json::from_str(expected).unwrap();
    assert_eq!(db.run(query).unwrap(), expected, "{query}");
}

#[test]
fn decimal_division_and_average_keep_all_nine_fractional_digits() {
    let temp = TempDir::new();
    fs::write(temp.0.join("D.csv"), "x\n123456789.123456789\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&db, "D { d:x/1 }", r#"[{"d":123456789.123456789}]"#);
    assert_exact_rows(
        &db,
        "D | stats { a:avg(x) }",
        r#"[{"a":123456789.123456789}]"#,
    );
}

#[test]
fn wide_sum_division_and_integer_average_remain_exact() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("L.csv"),
        "x\n9000000000000000001\n9000000000000000001\n9000000000000000001\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "L | stats {a:avg(x),s:sum(x)} {a,s,d:s/3}",
        r#"[{"a":9000000000000000001.000000000,"s":27000000000000000003,"d":9000000000000000001.000000000}]"#,
    );
    assert_exact_rows(
        &db,
        "L | stats {s:sum(x)} | stats {a:avg(s)}",
        r#"[{"a":27000000000000000003.000000000}]"#,
    );
}

#[test]
fn json_jsonl_and_csv_ingest_exact_decimal_tokens() {
    let temp = TempDir::new();
    fs::write(temp.0.join("J.json"), r#"[{"x":12345678.123456789}]"#).unwrap();
    fs::write(temp.0.join("Lines.jsonl"), "{\"x\":12345678.123456789}\n").unwrap();
    fs::write(temp.0.join("K.csv"), "x\n12345678.123456789\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for table in ["K", "J", "Lines"] {
        assert_exact_rows(&db, table, r#"[{"x":12345678.123456789}]"#);
        assert_exact_rows(
            &db,
            &format!("{table} | filter x == 12345678.123456789"),
            r#"[{"x":12345678.123456789}]"#,
        );
    }
}

#[test]
fn exact_division_rounds_once_and_checks_null_zero_and_overflow() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("R.csv"),
        "x,zero,max\n1,0,99999999999999999999999999999.999999999\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "R { below:x/2000000001, tie:x/2000000000, negative:-x/2000000000,              negativeDivisor:x/-2000000000, carry:1999999999/2000000000,              mixed:x/0.2, min:-9223372036854775808/1, missing:null/zero, missingDecimal:null/0.0, missingBoth:null/null }",
        r#"[{"below":0.000000000,"tie":0.000000001,"negative":-0.000000001,
             "negativeDivisor":-0.000000001,"carry":1.000000000,"mixed":5.000000000,
             "min":-9223372036854775808.000000000,"missing":null,"missingDecimal":null,"missingBoth":null}]"#,
    );
    for (query, diagnostic) in [
        ("R { d:x/zero }", "division by zero"),
        ("R { d:x/0.0 }", "division by zero"),
        ("R { d:max/0.1 }", "Overflow in Decimal division"),
    ] {
        let error = db.run(query).unwrap_err().to_string();
        assert!(error.contains(diagnostic), "{query}: {error}");
    }
}

#[test]
fn exact_division_keeps_each_rows_divisor_with_different_digit_counts() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("R.csv"),
        "id,n,d\n1,0.000000001,0.200000000\n\
         2,-9012262885592658161060786434.730317675,-8397073388383432429229393334.646082871\n\
         3,500.000000000,8.000000000\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "R { id, v:n/d } | order by id",
        r#"[{"id":1,"v":0.000000005},{"id":2,"v":1.073262370},{"id":3,"v":62.500000000}]"#,
    );
}

#[test]
fn exact_average_handles_large_totals_nulls_and_rounding() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("A.json"),
        r#"[{"x":99999999999999999999999999999.999999999,"y":-0.000000001,"z":0.000000001},
             {"x":99999999999999999999999999999.999999999,"y":0,"z":0},
             {"x":null,"y":null,"z":null}]"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "A | stats { large:avg(x), negative:avg(y), positive:avg(z) }",
        r#"[{"large":99999999999999999999999999999.999999999,
             "negative":-0.000000001,"positive":0.000000001}]"#,
    );
    for predicate in ["x is null", "x < 0"] {
        assert_exact_rows(
            &db,
            &format!("A | filter {predicate} | stats {{ a:avg(x) }}"),
            r#"[{"a":null}]"#,
        );
    }
}

#[test]
fn json_decimal_tokens_survive_nested_paths_escaped_strings_and_exponents() {
    let temp = TempDir::new();
    let source = temp.0.join("Nested.json");
    fs::write(
        &source,
        r#"[{"id":1,"objects":[null,{"~x/y":1.2345678123456789e7,"text":"\u0031\"\\2.99"}]}, {"id":2,"objects":[]}, {"id":3,"objects":null}]"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let query = "Nested | order by id";
    let expected = r#"[{"id":1,"objects":[null,{"~x/y":12345678.123456789,"text":"1\"\\2.99"}]},
                       {"id":2,"objects":[]},{"id":3,"objects":null}]"#;
    assert_exact_rows(&db, query, expected);
    let sql = db.sql(&db.plan(query).unwrap()).unwrap();
    let direct = sql_rows(&Connection::open_in_memory().unwrap(), &sql);
    assert_eq!(
        direct,
        serde_json::from_str::<Vec<Value>>(expected).unwrap()
    );

    fs::write(
        temp.0.join("Nested.schema.json"),
        r#"{"id":"Integer","objects":[{"~x/y":"Decimal","text":"String"}]}"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&db, query, expected);
    fs::write(&source, r#"[{"id":1,"objects":[{"~x/y":1e-12}]}]"#).unwrap();
    let error = db.run("Nested").unwrap_err().to_string();
    assert!(
        error.contains("objects[].~x/y") && error.contains("without loss"),
        "{error}"
    );
}

#[test]
fn json_array_inference_checks_eof_and_preserves_late_nested_fields() {
    let temp = TempDir::new();
    let path = temp.0.join("T.json");
    let data =
        r#"[{"id":1,"nested":[[null]]},{"id":2,"nested":[[12345678.123456789]],"late":true}]"#;
    fs::write(&path, format!("  {data}\n")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "T | filter id == 2",
        r#"[{"id":2,"nested":[[12345678.123456789]],"late":true}]"#,
    );
    for invalid in [format!("{data} invalid"), data.trim_end_matches(']').into()] {
        fs::write(&path, invalid).unwrap();
        fs::write(temp.0.join("Good.csv"), "id\n00501\n").unwrap();
        let error = Database::open_folder(&temp.0).err().unwrap();
        assert!(error.to_string().contains("T.json"), "{error}");
        let (db, warnings) = Database::open_folder_skipping_unsupported(&temp.0, None).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].to_string(), error.to_string());
        assert_exact_rows(&db, "Good", r#"[{"id":"00501"}]"#);
        for query in ["T", "Good | join T [t] on t.id == id"] {
            assert_eq!(db.run(query).unwrap_err().to_string(), error.to_string());
        }
        let sampled = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
        assert!(
            !sampled.catalog()["T"]
                .iter()
                .any(|field| field.name == "late")
        );
    }
}

#[test]
fn batch_keeps_incompatible_json_diagnostics_without_breaking_other_sources() {
    use std::process::Command;
    let temp = TempDir::new();
    let good = temp.0.join("Good.csv");
    fs::write(&good, "id\n00501\n").unwrap();
    fs::write(temp.0.join("Bad.json"), r#"[{"x":1},{"x":"abc"}]"#).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(args)
            .output()
            .unwrap()
    };
    let check_error = |stderr: &[u8]| {
        let text = String::from_utf8_lossy(stderr);
        for detail in ["Bad.json", "field \"x\"", "Integer", "String"] {
            assert!(text.contains(detail), "{text}");
        }
    };
    let scan = run(&["--scan"]);
    assert!(scan.status.success());
    assert!(String::from_utf8_lossy(&scan.stdout).contains("Good"));
    check_error(&scan.stderr);
    let query = run(&["-q", "Good"]);
    assert!(query.status.success());
    let rows: Value = serde_json::from_slice(&query.stdout).unwrap();
    assert_eq!(rows, json!([{"id":"00501"}]));
    assert!(query.stderr.is_empty());
    for statement in ["Bad", "Good | join Bad [b] on b.x == 1"] {
        let query = run(&["-q", statement]);
        assert!(!query.status.success());
        assert!(query.stdout.is_empty());
        check_error(&query.stderr);
        assert!(
            String::from_utf8_lossy(&query.stderr)
                .lines()
                .last()
                .unwrap()
                .contains("incompatible JSON types")
        );
    }

    fs::remove_file(good).unwrap();
    let scan = run(&["--scan"]);
    assert!(scan.status.success());
    assert!(scan.stdout.is_empty());
    check_error(&scan.stderr);
    let query = run(&["-q", "Bad"]);
    assert!(!query.status.success());
    check_error(&query.stderr);
}

#[test]
fn ordered_collect_prunes_by_selected_composite_keys_without_changing_lists() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "COPY (SELECT * FROM (VALUES (7,2,1,10), (3,1,1,2), (6,4,1,10),
               (1,1,1,10), (5,1,NULL,10), (4,1,2,10), (2,1,1,10))
               h(rowId, hotel, region, ceiling)) TO {} (FORMAT PARQUET);
         COPY (SELECT * FROM (VALUES (1,1,2,2), (2,1,1,1), (1,1,1,4),
               (1,1,1,2), (1,1,1,2), (1,2,3,2), (1,NULL,1,2))
               b(hotel, region, booking, nights)) TO {} (FORMAT PARQUET);",
            quote(&temp.0.join("Hotel.parquet")),
            quote(&temp.0.join("Booking.parquet"))
        ))
        .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (predicate, pruned) in [
        (
            "hotel == h.hotel and h.region == region and nights < h.ceiling",
            true,
        ),
        (
            "hotel == h.hotel and h.region == region and nights + 1 < h.ceiling",
            false,
        ),
        ("hotel == h.hotel or h.region == region", false),
    ] {
        let collect = format!(
            "{{ rowId, stays: collect(Booking | filter {predicate} {{ booking, nights }} | order by booking) }}"
        );
        let query = format!("Hotel [h] | order by rowId | limit 6 {collect}");
        let baseline = format!("Hotel [h] {collect} | order by rowId | limit 6");
        let plan = db.plan(&query).unwrap();
        assert_eq!(db.sql(&plan).unwrap().contains("EXISTS (SELECT 1"), pruned);
        assert_eq!(
            bag(db.execute(&plan).unwrap()),
            bag(db.run(&baseline).unwrap())
        );
    }
    let rows = db.run("Hotel [h] | order by rowId | limit 6 { rowId, stays: collect(Booking | filter hotel == h.hotel and h.region == region and nights < h.ceiling { booking, nights } | order by booking) }").unwrap();
    assert_eq!(
        bag(rows),
        bag(vec![
            json!({"rowId":1,"stays":[{"booking":1,"nights":2},{"booking":1,"nights":2},{"booking":1,"nights":4},{"booking":2,"nights":2}]}),
            json!({"rowId":2,"stays":[{"booking":1,"nights":2},{"booking":1,"nights":2},{"booking":1,"nights":4},{"booking":2,"nights":2}]}),
            json!({"rowId":3,"stays":[]}),
            json!({"rowId":4,"stays":[{"booking":3,"nights":2}]}),
            json!({"rowId":5,"stays":[]}),
            json!({"rowId":6,"stays":[]}),
        ])
    );
}

#[test]
fn checked_parquet_arithmetic_filters_match_and_report_each_bound() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    for (table, id) in [
        ("T", "6"),
        ("High", "9223372036854775807"),
        ("Low", "-9223372036854775808"),
    ] {
        connection.execute_batch(&format!(
            "COPY (SELECT * FROM (VALUES (5::BIGINT), ('{id}'::BIGINT), (NULL::BIGINT)) r(id)) TO {} (FORMAT PARQUET)",
            quote(&temp.0.join(format!("{table}.parquet")))
        )).unwrap();
    }
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&db, "T | filter id + 1 == 6", r#"[{"id":5}]"#);
    for (table, comparison) in [("High", "id + 1 == 6"), ("Low", "id - 1 == 4")] {
        let error = db
            .run(&format!("{table} | filter {comparison}"))
            .unwrap_err();
        assert!(
            error.to_string().contains("Overflow in Integer arithmetic"),
            "{error}"
        );
        assert_exact_rows(
            &db,
            &format!("{table} | filter id == 5 and {comparison}"),
            r#"[{"id":5}]"#,
        );
    }
}

#[test]
fn cli_warns_once_for_orders_lost_after_top_n_and_final_sort_restores_order() {
    use std::process::Command;
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "COPY (SELECT i AS id FROM range(10000) r(i)) TO {} (FORMAT PARQUET);
         COPY (SELECT i % 10000 AS hotelId FROM range(1000000) r(i)) TO {} (FORMAT PARQUET);",
            quote(&temp.0.join("Hotel.parquet")),
            quote(&temp.0.join("Booking.parquet")),
        ))
        .unwrap();
    let top = "Hotel | order by id desc | limit 5";
    let join = "| join Booking [b] on b.hotelId == id { id }";
    let descending: Vec<_> = (9995..10000).rev().flat_map(|id| [id; 100]).collect();
    for (query, warned, mut expected, ordered) in [
        (top.to_owned(), false, (9995..10000).rev().collect(), true),
        (format!("{top} {join}"), true, descending.clone(), false),
        (
            format!("{top} {join} | order by id desc"),
            false,
            descending,
            true,
        ),
        (
            format!("{top} | filter id < 9999"),
            true,
            (9995..9999).collect(),
            false,
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(["-q", &query])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{query}: {stderr}");
        assert_eq!(
            stderr.matches("intermediate order by").count(),
            usize::from(warned),
            "{query}: {stderr}"
        );
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        let mut ids: Vec<_> = rows.iter().map(|row| row["id"].as_i64().unwrap()).collect();
        if !ordered {
            expected.sort_unstable();
            ids.sort_unstable();
        }
        assert_eq!(ids, expected, "{query}");
    }
}

#[test]
fn csv_decimal_precision_diagnostic_suggests_explicit_float_sidecar() {
    let temp = TempDir::new();
    fs::write(temp.0.join("T.csv"), "x\n0.30000000000000004\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T").unwrap_err().to_string();
    assert!(
        error.contains("without loss")
            && error.contains("Float")
            && error.contains("schema sidecar"),
        "{error}"
    );
    fs::write(temp.0.join("T.schema.json"), r#"{"x":"Float"}"#).unwrap();
    assert_exact_rows(
        &Database::open_folder(&temp.0).unwrap(),
        "T",
        r#"[{"x":0.30000000000000004}]"#,
    );
}

#[test]
fn integer_division_uses_exact_fixed_width_math_against_an_independent_oracle() {
    use std::fmt::Write;

    let temp = TempDir::new();
    let mut csv = String::from("id,a,b\n");
    let mut pairs = vec![
        (i64::MIN, -1),
        (i64::MAX, -1),
        (i64::MIN, i64::MIN),
        (i64::MAX, i64::MIN),
        (1, 2_000_000_000),
        (-1, 2_000_000_000),
        (1, -2_000_000_000),
        (1, 2_000_000_001),
        (1, 1_999_999_999),
        (0, -11),
    ];
    let mut seed = 314159_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed as i64
    };
    pairs.extend((0..512).map(|_| (next(), next() | 1)));
    for (id, (a, b)) in pairs.iter().enumerate() {
        writeln!(csv, "{id},{a},{b}").unwrap();
    }
    writeln!(csv, "{},,0", pairs.len()).unwrap();
    writeln!(csv, "{},1,", pairs.len() + 1).unwrap();
    fs::write(temp.0.join("T.csv"), csv).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let plan = db.plan("T { id, x: a / b } | order by id").unwrap();
    let sql = db.sql(&plan).unwrap();
    assert!(
        sql.contains(" // ") && !sql.contains("string_split"),
        "{sql}"
    );
    let rows = db.execute(&plan).unwrap();
    assert_eq!(rows.len(), pairs.len() + 2);
    for (row, (a, b)) in rows.iter().zip(&pairs) {
        let numerator = i128::from(*a).abs() * 1_000_000_000;
        let denominator = i128::from(*b).abs();
        let units = (2 * numerator + denominator) / (2 * denominator);
        let sign = if units != 0 && (*a < 0) != (*b < 0) {
            "-"
        } else {
            ""
        };
        let text = format!(
            "{sign}{}.{:09}",
            units / 1_000_000_000,
            units % 1_000_000_000
        );
        assert_eq!(
            row["x"],
            serde_json::from_str::<Value>(&text).unwrap(),
            "{a} / {b}"
        );
    }
    assert!(rows[pairs.len()..].iter().all(|row| row["x"].is_null()));
}

#[test]
fn integer_division_still_checks_rows_before_limit_and_averages_rounded_values() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("T.csv"),
        "g,a,b\nzero,0,3\nvalues,1,3\nvalues,1,3\nvalues,2,3\nempty,,3\nlate,7,0\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T { x:a/b } | limit 1").unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
    assert_exact_rows(
        &db,
        "T | filter g != 'late' | group by g { m:avg(a/b) } | order by g",
        r#"[{"g":"empty","m":null},{"g":"values","m":0.444444444},{"g":"zero","m":0.000000000}]"#,
    );
    // Dividing the sum crosses the half-nanounit boundary. Averaging the
    // three rounded row values (zero, zero, one nanounit) stays below it.
    assert_exact_rows(
        &db,
        "T | filter g == 'values' | stats { m:avg(a/3000000000), s:sum(a) } { m, d:s/6000000000 }",
        r#"[{"m":0.000000000,"d":0.000000001}]"#,
    );
}

#[test]
fn declared_integer_import_rejects_fractions_before_filtering_in_each_format() {
    let temp = TempDir::new();
    for (filename, invalid, valid) in [
        ("T.csv", "x\n2\n1.7\n", "x\n2\n9223372036854775807.0\n"),
        (
            "T.json",
            r#"[{"x":2},{"x":1.7}]"#,
            r#"[{"x":2},{"x":9223372036854775807.0}]"#,
        ),
        (
            "T.jsonl",
            "{\"x\":2}\n{\"x\":1.7}\n",
            "{\"x\":2}\n{\"x\":9223372036854775807.0}\n",
        ),
    ] {
        let path = temp.0.join(filename);
        fs::write(temp.0.join("T.schema.json"), r#"{"x":"Integer"}"#).unwrap();
        for sample in [None, Some(1)] {
            for token in ["1.7", "1.00000000000000001", "9223372036854775808"] {
                fs::write(&path, invalid.replace("1.7", token)).unwrap();
                let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
                let error = db.run("T | filter x == 2").unwrap_err().to_string();
                assert!(
                    error.contains(&format!("{filename}: x"))
                        && error.contains("without loss as Integer"),
                    "{token}: {error}"
                );
            }
            fs::write(&path, valid).unwrap();
            let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
            assert_exact_rows(
                &db,
                "T | order by x",
                r#"[{"x":2},{"x":9223372036854775807}]"#,
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn csv_large_identifier_diagnostic_offers_lossless_string_sidecar() {
    let temp = TempDir::new();
    let id = "123456789012345678901234567890123";
    fs::write(temp.0.join("T.csv"), format!("id\n{id}\n")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T").unwrap_err().to_string();
    assert!(
        error.contains("String")
            && error.contains("exact")
            && error.contains("Float")
            && error.contains("approximation"),
        "{error}"
    );
    fs::write(temp.0.join("T.schema.json"), r#"{"id":"String"}"#).unwrap();
    assert_eq!(
        Database::open_folder(&temp.0).unwrap().run("T").unwrap(),
        [json!({"id":id})]
    );
}

#[test]
fn cli_warns_for_projected_top_n_and_final_sort_orders_full_membership() {
    use std::process::Command;

    let temp = TempDir::new();
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "COPY (SELECT id FROM range(100000) r(id) ORDER BY hash(id)) TO {} (FORMAT PARQUET)",
            quote(&temp.0.join("T.parquet")),
        ))
        .unwrap();
    let top_n = "T | order by id desc | limit 50000 { id }";
    for (query, sorted) in [
        (top_n.to_owned(), false),
        (format!("{top_n} | order by id desc"), true),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(["-q", &query])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.matches("intermediate order by").count(),
            usize::from(!sorted),
            "{stderr}"
        );
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        let ids: Vec<_> = rows.iter().map(|row| row["id"].as_i64().unwrap()).collect();
        if sorted {
            assert!(ids.windows(2).all(|pair| pair[0] > pair[1]));
        }
        let mut membership = ids;
        membership.sort_unstable();
        assert!(membership.into_iter().eq(50_000..100_000));
    }
}

#[test]
fn lossless_parquet_decimals_allow_predicate_pushdown_and_preserve_exact_values() {
    let temp = TempDir::new();
    let path = temp.0.join("Prices.parquet");
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "COPY (SELECT id, CASE WHEN id = 5 THEN
            '99999999999999999999999999999.123456789'::DECIMAL(38,9)
            WHEN id = 6 THEN NULL ELSE '-12345678.123456789'::DECIMAL(38,9) END AS price,
            CASE WHEN id = 5 THEN [{{amount: 12.50::DECIMAL(12,2)}}, NULL] END AS items
            FROM range(100) AS t(id)) TO {} (FORMAT PARQUET)",
        quote(&path)
    ))
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let query = "Prices | filter id == 5 { id }";
    let sql = db.sql(&db.plan(query).unwrap()).unwrap();
    assert!(
        !sql.contains("without loss") && !sql.contains("MATERIALIZED"),
        "{sql}"
    );
    let explain: String = conn
        .query_row(&format!("EXPLAIN (FORMAT JSON) {sql}"), [], |row| {
            row.get(1)
        })
        .unwrap();
    assert!(
        explain.contains("READ_PARQUET") && explain.contains("id=5"),
        "{explain}"
    );
    assert!(
        !explain.contains("price") && !explain.contains("items"),
        "{explain}"
    );
    assert_exact_rows(&db, query, r#"[{"id":5}]"#);
    assert_exact_rows(
        &db,
        "Prices | filter id >= 5 and id <= 6 | order by id",
        r#"[{"id":5,"price":99999999999999999999999999999.123456789,"items":[{"amount":12.500000000},null]},{"id":6,"price":null,"items":null}]"#,
    );
}

#[test]
fn parquet_decimal_scan_checks_only_narrowing_fields_and_rechecks_replaced_sources() {
    let temp = TempDir::new();
    let path = temp.0.join("Prices.parquet");
    let conn = Connection::open_in_memory().unwrap();
    let write = |amount: &str, output: &Path| {
        conn.execute_batch(&format!(
            "COPY (SELECT id, [{{safe: 12.50::DECIMAL(12,2), price: {amount}}},NULL] AS items
                FROM range(3) AS t(id)) TO {} (FORMAT PARQUET)",
            quote(output)
        ))
        .unwrap();
    };
    write("1.125::DECIMAL(12,3)", &path);
    let original = Database::open_folder(&temp.0).unwrap();
    let update = temp.0.join("replacement.parquet");
    write(
        "CASE WHEN id = 2 THEN 0.0000000001::DECIMAL(12,10) ELSE 1.125::DECIMAL(12,10) END",
        &update,
    );
    fs::rename(update, &path).unwrap();

    let query = "Prices | filter id == 0 { id, items }";
    let error = original.run(query).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Prices.items[].price: value cannot be represented without loss"),
        "{error}"
    );
    let fresh = Database::open_folder(&temp.0).unwrap();
    let sql = fresh.sql(&fresh.plan(query).unwrap()).unwrap();
    assert!(
        !sql.contains("Prices.items[].safe: value cannot be represented without loss"),
        "{sql}"
    );
    assert!(
        sql.contains("Prices.items[].price: value cannot be represented without loss"),
        "{sql}"
    );
    assert!(fresh.run(query).is_err());
}

#[test]
fn parquet_decimal_checks_the_whole_digit_budget_before_filtering() {
    let temp = TempDir::new();
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "COPY (SELECT 0 AS id, 1::DECIMAL(38,0) AS price
        UNION ALL SELECT 1, '100000000000000000000000000000'::DECIMAL(38,0))
        TO {} (FORMAT PARQUET);
        COPY (SELECT '99999999999999999999999999999.99'::DECIMAL(31,2) AS price)
        TO {} (FORMAT PARQUET);",
        quote(&temp.0.join("Wide.parquet")),
        quote(&temp.0.join("Fits.parquet")),
    ))
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("Wide | filter id == 0 { id, price }").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Wide.price: value cannot be represented without loss"),
        "{error}"
    );
    assert_exact_rows(
        &db,
        "Fits",
        r#"[{"price":99999999999999999999999999999.990000000}]"#,
    );
}

#[test]
fn csv_rejects_ragged_records_instead_of_skipping_or_changing_dialect() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    for (contents, record, actual) in [
        ("id,price\n1,2\n3,4,5\n".into(), 3, 3),
        ("id,price\n1,2\n3\n".into(), 3, 1),
        (
            format!("id;price\n{}3;4;5\n", "1;2\n".repeat(3000)),
            3002,
            3,
        ),
    ] {
        fs::write(&path, contents).unwrap();
        for sample in [None, Some(1)] {
            let error = Database::open_folder_with_sample(&temp.0, sample)
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains("T.csv")
                    && error.contains(&format!("record {record}"))
                    && error.contains("expected 2")
                    && error.contains(&format!("found {actual}")),
                "{error}"
            );
        }
    }
}

#[test]
fn csv_validation_preserves_quoted_records_alternate_delimiters_and_single_fields() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("T.csv"),
        "\r\nid;note\r\n1;\"foo;bar\"\r\n\r\n2;\"line one\r\nline two\"\r\n",
    )
    .unwrap();
    fs::write(temp.0.join("Single.csv"), "\"id,price\"\nHello\nWorld\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "T | order by id",
        r#"[{"id":1,"note":"foo;bar"},{"id":2,"note":"line one\r\nline two"}]"#,
    );
    assert_exact_rows(
        &db,
        "Single | order by `id,price`",
        r#"[{"id,price":"Hello"},{"id,price":"World"}]"#,
    );
}

#[test]
fn materialized_equality_joins_use_hash_joins_and_match_brute_force() {
    use std::fmt::Write;

    let temp = TempDir::new();
    // Duplicate and missing keys on both sides, and keys without a partner.
    let side = |step: i64, offset: i64| -> Vec<(i64, Option<i64>)> {
        (0..300)
            .map(|id| (id, (id % 11 != 0).then_some((id * step + offset) % 90)))
            .collect()
    };
    let (left, right) = (side(7, 0), side(5, 40));
    for (name, rows) in [("L", &left), ("R", &right)] {
        let key = |key: &Option<i64>, none: &str| key.map_or(none.into(), |key| key.to_string());
        let mut csv = String::from("id,k,x\n");
        let mut json = String::new();
        for (id, k) in rows {
            writeln!(csv, "{id},{},{}.5", key(k, ""), id % 5).unwrap();
            writeln!(json, r#"{{"id":{id},"o":{{"k":{}}}}}"#, key(k, "null")).unwrap();
        }
        fs::write(temp.0.join(format!("{name}.csv")), csv).unwrap();
        fs::write(temp.0.join(format!("{name}j.jsonl")), json).unwrap();
    }
    let db = Database::open_folder(&temp.0).unwrap();
    let pairs = |keep: &dyn Fn(i64, i64) -> bool, outer: bool| -> Vec<Value> {
        let mut rows = Vec::new();
        for (l, lk) in &left {
            let mut matched = false;
            for (r, rk) in &right {
                if lk.is_some() && lk == rk && keep(*l, *r) {
                    matched = true;
                    rows.push(json!({"l": l, "r": r}));
                }
            }
            if outer && !matched {
                rows.push(json!({"l": l, "r": null}));
            }
        }
        rows
    };
    let connection = Connection::open_in_memory().unwrap();
    let all = |_: i64, _: i64| true;
    let bigger = |l: i64, r: i64| l % 5 > r % 5;
    for (query, expected) in [
        (
            "L | join R [r] on r.k == k { l: id, r: r.id }",
            pairs(&all, false),
        ),
        (
            "L | left join R [r] on r.k == k { l: id, r: r.id }",
            pairs(&all, true),
        ),
        (
            "L | left join R [r] on r.k == k and x > r.x { l: id, r: r.id }",
            pairs(&bigger, true),
        ),
        (
            "Lj | join Rj [r] on r.o.k == o.k { l: id, r: r.id }",
            pairs(&all, false),
        ),
        (
            "Lj | left join R [r] on o.k == r.k { l: id, r: r.id }",
            pairs(&all, true),
        ),
        // The second join uses a field of the record added by the first.
        (
            "L | join L [m] on m.id == id | join R [r] on r.k == m.k { l: id, r: r.id }",
            pairs(&all, false),
        ),
    ] {
        let plan = db.plan(query).unwrap();
        assert_eq!(bag(db.execute(&plan).unwrap()), bag(expected), "{query}");
        let explain = format!("EXPLAIN {}", db.sql(&plan).unwrap());
        let physical: String = connection
            .query_row(&explain, [], |row| row.get(1))
            .unwrap();
        assert!(
            physical.contains("HASH_JOIN") && !physical.contains("NESTED_LOOP"),
            "{query}\n{physical}"
        );
    }
    // Conditions that can fail keep left-to-right short-circuiting.
    fs::write(temp.0.join("Z.csv"), "id,d\n1,0\n2,2\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "Z | join Z [z] on z.id == id and d != 0 and 4 // d == 2 { id }",
        r#"[{"id":2}]"#,
    );
    assert!(
        db.run("Z | join Z [z] on z.id == id and 4 // d == 2")
            .is_err()
    );
}

#[test]
fn unzoned_timestamps_reject_utc_offsets() {
    let temp = TempDir::new();
    fs::write(temp.0.join("One.csv"), "id\n1\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for function in ["timestamp", "timestamp_ns"] {
        for (text, valid) in [
            ("2026-01-01T12:00:00", true),
            ("2026-01-01T12:00:00Z", true),
            ("2026-01-01T12:00:00+00:00", true),
            ("2026-01-01T12:00:00.25", true),
            ("2026-01-01", true),
            ("2026-01-01T12:00:00+05:00", false),
            ("2026-01-01 12:00:00-05", false),
            ("2026-01-01T12:00:00.123456+00:30", false),
        ] {
            let result = db.run(&format!("One {{ t: {function}('{text}') }}"));
            assert_eq!(result.is_ok(), valid, "{function}({text}): {result:?}");
            if let Err(error) = result {
                assert!(error.to_string().contains("timestamp_tz"), "{error}");
            }
        }
    }
    assert!(
        db.run("One { t: timestamp_tz('2026-01-01T12:00:00+05:00') }")
            .is_ok()
    );
    for ty in ["Timestamp", "Timestamp(ns)"] {
        fs::write(temp.0.join("C.schema.json"), format!(r#"{{"at":"{ty}"}}"#)).unwrap();
        fs::write(
            temp.0.join("J.schema.json"),
            format!(r#"{{"at":"{ty}","o":{{"xs":["{ty}"]}}}}"#),
        )
        .unwrap();
        for (at, valid) in [
            ("2026-01-01T12:00:00", true),
            ("2026-01-01T12:00:00Z", true),
            ("2026-01-01T12:00:00+05:00", false),
        ] {
            fs::write(temp.0.join("C.csv"), format!("id,at\n1,{at}\n2,\n")).unwrap();
            fs::write(
                temp.0.join("J.json"),
                format!(r#"[{{"at":null,"o":{{"xs":["{at}",null]}}}}]"#),
            )
            .unwrap();
            let db = Database::open_folder(&temp.0).unwrap();
            for (query, path) in [
                ("C | order by id { at }", "C.csv: at"),
                ("J { at: o.xs[0] }", "J.json: o.xs[]"),
            ] {
                match db.run(query) {
                    Ok(rows) => {
                        assert!(valid, "{ty} {query}: {rows:?}");
                        assert_eq!(rows[0]["at"], "2026-01-01 12:00:00");
                    }
                    Err(error) => {
                        assert!(
                            !valid && error.to_string().contains(path),
                            "{query}: {error}"
                        )
                    }
                }
            }
        }
    }
}

#[test]
fn csv_infers_float_for_nan_and_strings_for_exponent_codes() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    for (values, ty) in [
        (["2.5", "nan", "1"], "Float"),
        (["1", "2", "-Inf"], "Float"),
        (["12E4", "13E05", "7E1"], "String"),
        (["12E4", "", "7E1"], "String"),
        (["12E4", "13", "7E1"], "Decimal"),
        (["12e4", "13e5", "7e1"], "Decimal"),
        (["1.2E4", "1.3E4", "7.0E1"], "Decimal"),
        (["1e-3", "1e-4", "1e+5"], "Decimal"),
        (["nancy", "inf", "nan"], "String"),
        // DuckDB reads these as 31, 5, and -31.
        (["0x1F", "0x2A", "7"], "String"),
        (["0b101", "1", "2"], "String"),
        (["-0X1f", "1.5", "2"], "String"),
        // Float cannot hold every whole number above 2^53.
        (["9007199254740992", "nan", "1"], "Float"),
        (["9007199254740993", "nan", "1"], "String"),
        (["-9223372036854775808", "nan", "1"], "String"),
        (["123456789012345678901234", "nan", "1"], "String"),
    ] {
        let body: String = (0..)
            .zip(values)
            .map(|(id, value)| format!("{id},{value}\n"))
            .collect();
        fs::write(&path, format!("id,x\n{body}")).unwrap();
        for sample in [None, Some(3)] {
            let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
            assert_eq!(format!("{:#}", db.catalog()["T"][1].ty), ty, "{values:?}");
            assert_eq!(db.run("T { id }").unwrap().len(), 3);
            if ty == "String" {
                let rows = db.run("T | order by id").unwrap();
                for (row, value) in rows.iter().zip(values) {
                    assert_eq!(row["x"].as_str().unwrap_or(""), value);
                }
            }
        }
    }
    // A sample that misses the NaN must agree with full inference.
    fs::write(&path, "id,x\n1,2\n2,nan\n").unwrap();
    let db = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
    assert_exact_rows(
        &db,
        "T | order by id",
        r#"[{"id":1,"x":2.0},{"id":2,"x":"NaN"}]"#,
    );
    // A replaced file keeps the String type instead of reading a number.
    fs::write(&path, "id,x\n1,12E4\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    fs::write(&path, "id,x\n1,12E4\n2,13E5\n").unwrap();
    assert_exact_rows(
        &db,
        "T | order by id { x }",
        r#"[{"x":"12E4"},{"x":"13E5"}]"#,
    );
    // An explicit declaration wins over both rules.
    fs::write(temp.0.join("T.schema.json"), r#"{"x":"Decimal"}"#).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "T | order by id { x }",
        r#"[{"x":120000.000000000},{"x":1300000.000000000}]"#,
    );
}

#[test]
fn a_query_opens_only_the_files_it_names() {
    let temp = TempDir::new();
    fs::write(temp.0.join("A.csv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("B.csv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("odd name.csv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("Bad.json"), "{ not json").unwrap();
    for (query, names) in [
        ("A", vec!["A"]),
        ("A | join B [b] on b.id == id", vec!["A", "B"]),
        ("A { bs: collect(B | filter id == 1) }", vec!["A", "B"]),
        (
            "B | filter id == 1 as X\nX | join A [a] on a.id == id",
            vec!["A", "B"],
        ),
        ("`odd name`", vec!["odd name"]),
    ] {
        let (db, warnings) = Database::open_folder_for_query(&temp.0, None, query).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(db.catalog().keys().collect::<Vec<_>>(), names, "{query}");
        assert_eq!(db.run(query).unwrap().len(), 1, "{query}");
    }
    // A binding still cannot shadow a file that the query does not otherwise use.
    let query = "A as B\nA";
    let (db, _) = Database::open_folder_for_query(&temp.0, None, query).unwrap();
    assert!(
        db.run(query)
            .unwrap_err()
            .to_string()
            .contains("already defined")
    );
    let (db, warnings) = Database::open_folder_for_query(&temp.0, None, "Bad").unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(db.run("Bad").unwrap_err().to_string().contains("Bad.json"));
}

#[test]
fn unusable_files_leave_the_rest_of_the_folder_queryable() {
    use std::process::Command;
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    fs::write(temp.0.join("Good.csv"), "id\n1\n").unwrap();
    let whole = temp.0.join("Cut.parquet");
    connection
        .execute_batch(&format!(
            "COPY (SELECT * FROM range(1000)) TO {} (FORMAT PARQUET)",
            quote(&whole)
        ))
        .unwrap();
    let bytes = fs::read(&whole).unwrap();
    fs::write(&whole, &bytes[..bytes.len() / 2]).unwrap();
    fs::write(temp.0.join("Empty.parquet"), "").unwrap();
    fs::write(temp.0.join("Text.parquet"), "not a parquet file").unwrap();
    fs::write(temp.0.join("Two.csv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("Two.json"), r#"[{"id":2}]"#).unwrap();
    fs::write(temp.0.join("Three.csv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("Three.json"), "[]").unwrap();
    fs::write(temp.0.join("Three.tsv"), "id\n1\n").unwrap();
    fs::write(temp.0.join("Zip.csv.gz"), "").unwrap();
    fs::write(temp.0.join("Good.csv.gz"), "").unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_santaql"))
            .arg(&temp.0)
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        (output.status.success(), stderr)
    };
    assert_eq!(run(&["-q", "Good"]), (true, String::new()));
    let (ok, warnings) = run(&["--scan"]);
    assert!(ok, "{warnings}");
    for (name, reason) in [
        ("Cut", "Cut.parquet"),
        ("Empty", "Empty.parquet"),
        ("Text", "Text.parquet"),
        ("Two", "duplicate source name"),
        ("Three", "duplicate source name"),
        ("Zip", "decompress it to Zip.csv"),
    ] {
        assert!(warnings.contains(reason), "{warnings}");
        for query in [name.into(), format!("Good | join {name} [x] on x.id == id")] {
            let (ok, error) = run(&["-q", &query]);
            assert!(!ok && error.contains(reason), "{query}: {error}");
        }
    }
    assert!(!warnings.contains("Good.csv.gz"), "{warnings}");
    assert!(Database::open_folder(&temp.0).is_err());
}

#[test]
fn tsv_files_split_only_on_tabs() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("T.tsv"),
        "id\tnote\tprice\n1\ta, b, c\t2.5\n2\td, e, f\t\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("One.tsv"),
        "last, first\nDoe, Jane\nRoe, Rick\n",
    )
    .unwrap();
    for sample in [None, Some(1)] {
        let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
        assert_exact_rows(
            &db,
            "T | order by id",
            r#"[{"id":1,"note":"a, b, c","price":2.500000000},{"id":2,"note":"d, e, f","price":null}]"#,
        );
        assert_eq!(db.run("One").unwrap().len(), 2);
    }
    for (body, expected) in [
        ("id\tx\n1\t2\n3\n", "expected 2 fields, found 1"),
        ("Report\nid\tx\n1\t2\n", "starts a table of 2 fields"),
    ] {
        fs::write(temp.0.join("T.tsv"), body).unwrap();
        let error = Database::open_folder(&temp.0).err().unwrap().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn unused_parquet_columns_cannot_fail_a_query() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "COPY (SELECT * FROM (VALUES
                (1, 18446744073709551615::UBIGINT, 0.123456789012345678::DECIMAL(38,18), {{'u': 18446744073709551615::UBIGINT, 'n': 7}}),
                (1, 5::UBIGINT, 0.5::DECIMAL(38,18), {{'u': 5::UBIGINT, 'n': 8}})) AS t(id, hash, dec, o))
             TO {} (FORMAT PARQUET)",
            quote(&temp.0.join("U.parquet"))
        ))
        .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (query, expected) in [
        ("U { id }", r#"[{"id":1},{"id":1}]"#),
        ("U | filter id == 1 | stats { n: count() }", r#"[{"n":2}]"#),
        ("U { id } | distinct", r#"[{"id":1}]"#),
        ("U | order by id { id }", r#"[{"id":1},{"id":1}]"#),
        (
            "U | join U [b] on b.id == id | stats { n: count() }",
            r#"[{"n":4}]"#,
        ),
    ] {
        assert_exact_rows(&db, query, expected);
    }
    // Anything that depends on the column still reports it, even when the
    // final output drops the column.
    for query in [
        "U",
        "U { hash }",
        "U { dec }",
        "U { x: o.u }",
        "U | filter hash == 5 { id }",
        "U | distinct { id }",
        "U | order by id | limit 1 { id }",
        "U | stats { n: count(hash) }",
        "U | join U [b] on b.id == id { b }",
        "U { all: collect(U) }",
        "U | expand [hash] as h { id }",
    ] {
        let plan = db.plan(query);
        if let Ok(plan) = plan {
            assert!(db.execute(&plan).is_err(), "{query}");
        } else {
            assert!(query.contains("expand"), "{query}: {plan:?}");
        }
    }
}

#[test]
fn parquet_single_precision_floats_equal_their_decimal_spelling() {
    let temp = TempDir::new();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "COPY (SELECT * FROM (VALUES
                (1, 0.1::FLOAT, 0.1::DOUBLE, [0.1::FLOAT, NULL], {{'f': 0.1::FLOAT}}),
                (2, 'nan'::FLOAT, 2.0, [], NULL),
                (3, 16777216::FLOAT, 3.0, NULL, {{'f': 3.4028235e38::FLOAT}}),
                (4, '-inf'::FLOAT, 4.0, NULL, {{'f': NULL}})) AS t(id, f, d, fs, o))
             TO {} (FORMAT PARQUET)",
            quote(&temp.0.join("F.parquet"))
        ))
        .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for query in [
        "F | filter f == 0.1 { id }",
        "F | filter f == d { id }",
        "F | filter fs[0] == 0.1 { id }",
        "F | filter o.f == 0.1 { id }",
    ] {
        assert_exact_rows(&db, query, r#"[{"id":1}]"#);
    }
    assert_exact_rows(
        &db,
        "F | filter f > 0.1 and f < 20000000 { id }",
        r#"[{"id":3}]"#,
    );
    assert_exact_rows(
        &db,
        "F | order by id { f, fs, o }",
        r#"[{"f":0.1,"fs":[0.1,null],"o":{"f":0.1}},{"f":"NaN","fs":[],"o":null},
            {"f":16777216.0,"fs":null,"o":{"f":3.4028235e38}},{"f":"-Infinity","fs":null,"o":{"f":null}}]"#,
    );
}

#[test]
fn computed_equality_keys_keep_their_errors_and_skip_absent_pairs() {
    let temp = TempDir::new();
    fs::write(temp.0.join("H.csv"), "id\n0\n1\n2\n").unwrap();
    fs::write(
        temp.0.join("B.csv"),
        "id,hid,z\n1,0,1\n2,1,1\n3,1,1\n4,,0\n",
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let counts = "H [h] { id, n: length(collect(B | filter hid + 0 == h.id)) } | order by id";
    assert_exact_rows(
        &db,
        counts,
        r#"[{"id":0,"n":1},{"id":1,"n":2},{"id":2,"n":0}]"#,
    );
    assert_exact_rows(
        &db,
        "H | left join B [b] on b.hid + 1 == id + 1 { id, b: b.id } | order by id, b",
        r#"[{"id":0,"b":1},{"id":1,"b":2},{"id":1,"b":3},{"id":2,"b":null}]"#,
    );
    // Neither input form may leave a cross product behind.
    let connection = Connection::open_in_memory().unwrap();
    let parquet = TempDir::new();
    for name in ["H", "B"] {
        connection
            .execute_batch(&format!(
                "COPY (SELECT * FROM read_csv({})) TO {} (FORMAT PARQUET)",
                quote(&temp.0.join(format!("{name}.csv"))),
                quote(&parquet.0.join(format!("{name}.parquet")))
            ))
            .unwrap();
    }
    for folder in [&temp.0, &parquet.0] {
        let db = Database::open_folder(folder).unwrap();
        let plan = db.plan(counts).unwrap();
        assert_eq!(
            db.execute(&plan).unwrap(),
            [
                json!({"id":0,"n":1}),
                json!({"id":1,"n":2}),
                json!({"id":2,"n":0})
            ]
        );
        let explain = format!("EXPLAIN {}", db.sql(&plan).unwrap());
        let physical: String = connection
            .query_row(&explain, [], |row| row.get(1))
            .unwrap();
        assert!(
            !physical.contains("CROSS_PRODUCT") && !physical.contains("NESTED_LOOP"),
            "{physical}"
        );
    }
    // A zero divisor fails once there is a pair to compare, and not before.
    let nested = "H [h] | filter id > LOW { n: length(collect(B | filter 1 // z == h.id)) }";
    let joined = "H | filter id > LOW | join B [b] on 1 // b.z == id";
    let left = "H | filter id > LOW | left join B [b] on 1 // b.z == id";
    let reversed = "B | join B [none] on none.id == id + 100 | join H [h] on 1 // z == h.id";
    for query in [nested, joined, left] {
        let error = db.run(&query.replace("LOW", "0")).unwrap_err().to_string();
        assert!(error.contains("division by zero"), "{query}: {error}");
        assert_eq!(
            db.run(&query.replace("LOW", "9")).unwrap().len(),
            0,
            "{query}"
        );
    }
    assert_eq!(db.run(reversed).unwrap().len(), 0);
    let empty_right = "B | left join H [h] on 1 // z == h.id and h.id > 9 { id }";
    assert!(db.run(empty_right).is_err());
    // A skipped branch never evaluates its keys.
    assert_exact_rows(
        &db,
        "H [h] { ok: id < 9 or length(collect(B | filter 1 // z == h.id)) > 0 } | distinct",
        r#"[{"ok":true}]"#,
    );
}

#[test]
fn csv_decimal_fast_path_matches_an_exact_oracle() {
    use std::fmt::Write;

    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    // Accepted spellings and their value in billionths, with each boundary of
    // the 18-digit fast path and of Decimal(38,9).
    let billion = 1_000_000_000_i128;
    let mut cases: Vec<(String, i128)> = [
        ("0.5", billion / 2),
        ("-0", 0),
        ("+7.25", 7_250_000_000),
        (".000000001", 1),
        ("-.5", -billion / 2),
        ("3.", 3 * billion),
        ("999999999.999999999", 10_i128.pow(18) - 1),
        ("-999999999.999999999", 1 - 10_i128.pow(18)),
        ("1000000000", 10_i128.pow(18)),
        ("-1000000000.000000001", -10_i128.pow(18) - 1),
        ("1.2500000000000", 1_250_000_000),
        ("1.5e2", 150 * billion),
        ("1e-9", 1),
        ("2500E-3", 2_500_000_000),
        ("  8.5  ", 8_500_000_000),
        (
            "99999999999999999999999999999.999999999",
            10_i128.pow(38) - 1,
        ),
    ]
    .map(|(text, units)| (text.into(), units))
    .into();
    let mut seed = 7_u64;
    for _ in 0..5000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let units = i128::from(seed as i64 >> (seed >> 58));
        let sign = if units < 0 { "-" } else { "" };
        let size = units.unsigned_abs();
        cases.push((
            format!("{sign}{}.{:09}", size / 1_000_000_000, size % 1_000_000_000),
            units,
        ));
    }
    let mut body = String::from("id,price\n");
    for (id, (text, _)) in cases.iter().enumerate() {
        writeln!(body, "{id},{text}").unwrap();
    }
    writeln!(body, "{},", cases.len()).unwrap();
    fs::write(&path, body).unwrap();
    fs::write(temp.0.join("T.schema.json"), r#"{"price":"Decimal"}"#).unwrap();
    for sample in [None, Some(1)] {
        let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
        let rows = db.run("T | order by id").unwrap();
        assert_eq!(rows.len(), cases.len() + 1);
        for (row, (text, units)) in rows.iter().zip(&cases) {
            let size = units.unsigned_abs();
            let sign = if *units < 0 { "-" } else { "" };
            let exact = format!("{sign}{}.{:09}", size / 1_000_000_000, size % 1_000_000_000);
            assert_eq!(row["price"].to_string(), exact, "{text}");
        }
        assert!(rows[cases.len()]["price"].is_null());
    }
    // A bad value on a row that the filter drops must still be reported.
    for bad in [
        "0.0000000001",
        "15e-10",
        "1_000",
        "abc",
        "1.2.3",
        "-",
        ".",
        "0x10",
        "NaN",
        "\t5",
        "100000000000000000000000000000",
    ] {
        fs::write(&path, format!("id,price\n1,2.5\n2,{bad}\n")).unwrap();
        let db = Database::open_folder(&temp.0).unwrap();
        let error = db.run("T | filter id == 1").unwrap_err().to_string();
        assert!(error.contains("without loss"), "{bad}: {error}");
    }
}

#[test]
fn json_integers_beyond_64_bits_infer_as_decimal_like_csv() {
    let temp = TempDir::new();
    for (file, body) in [
        (
            "T.json",
            r#"[{"id":1,"n":12345678901234567890,"xs":[1,-9223372036854775809]},{"id":2,"n":5,"xs":[]}]"#,
        ),
        (
            "T.jsonl",
            "{\"id\":1,\"n\":12345678901234567890,\"xs\":[1,-9223372036854775809]}\n{\"id\":2,\"n\":5,\"xs\":[]}\n",
        ),
    ] {
        fs::write(temp.0.join(file), body).unwrap();
        for sample in [None, Some(1)] {
            let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
            assert_exact_rows(
                &db,
                "T | order by id",
                r#"[{"id":1,"n":12345678901234567890.000000000,"xs":[1.000000000,-9223372036854775809.000000000]},{"id":2,"n":5.000000000,"xs":[]}]"#,
            );
        }
        fs::remove_file(temp.0.join(file)).unwrap();
    }
    // Integers never fall back to an approximate Float.
    fs::write(
        temp.0.join("T.json"),
        r#"[{"n":100000000000000000000000000000}]"#,
    )
    .unwrap();
    let error = Database::open_folder(&temp.0).err().unwrap().to_string();
    assert!(
        error.contains("T.json") && error.contains("String"),
        "{error}"
    );
    // A sample that misses the large value reports it instead of rounding.
    fs::write(
        temp.0.join("T.json"),
        r#"[{"n":1},{"n":12345678901234567890}]"#,
    )
    .unwrap();
    let db = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
    let error = db.run("T").unwrap_err().to_string();
    assert!(error.contains("full inference"), "{error}");
}

#[test]
fn year_reads_dates_and_timestamps() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("T.csv"),
        "id,day,at,ns\n1,2024-02-29,1969-12-31T23:59:59,2026-12-31T23:59:59.999999999\n2,,,\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("T.schema.json"),
        r#"{"day":"Date","at":"Timestamp","ns":"Timestamp(ns)"}"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(
        &db,
        "T { id, a: year(day), b: year(at), c: year(ns) } | order by id",
        r#"[{"id":1,"a":2024,"b":1969,"c":2026},{"id":2,"a":null,"b":null,"c":null}]"#,
    );
    assert_exact_rows(
        &db,
        "T | filter year(day) == 2024 | group by year(day) y { n: count() }",
        r#"[{"y":2024,"n":1}]"#,
    );
    assert_exact_rows(
        &db,
        "T | limit 1 { y: year(date('2027-01-01')) }",
        r#"[{"y":2027}]"#,
    );
    for (query, expected) in [
        ("T { y: year(id) }", "Date or Timestamp"),
        ("T { y: year('2024-01-01') }", "date(...)"),
        (
            "T { y: year(timestamp_tz('2024-01-01T00:00:00+00:00')) }",
            "time zone",
        ),
        ("T { y: year() }", "one argument"),
    ] {
        let error = db.run(query).unwrap_err().to_string();
        assert!(error.contains(expected), "{query}: {error}");
    }
}

#[test]
fn json_duplicate_key_error_omits_backend_settings() {
    let temp = TempDir::new();
    fs::write(temp.0.join("T.json"), r#"[{"id":1,"id":2}]"#).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T").unwrap_err().to_string();
    assert!(
        error.contains("T.json") && error.contains("duplicate key \"id\""),
        "{error}"
    );
    assert!(
        !error.contains("auto_detect") && !error.contains("ignore_errors"),
        "{error}"
    );
}

#[test]
fn csv_rejects_title_lines_above_a_delimited_header() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    let sidecar = temp.0.join("T.schema.json");
    for (titles, title_records) in [
        ("Sales report\n", 1),
        ("\"Sales report\"\n", 1),
        ("Sales report\n\n", 1),
        ("Sales report\nQ4\n", 2),
        ("\u{feff}Sales report\r\n", 1),
    ] {
        for delimiter in [",", ";", "\t", "|"] {
            // A ragged or total row must not hide the table either.
            for tail in ["", "3,c\n", "Total\n"] {
                let table = format!("id,name,qty\n{}{tail}", "1,a,2\n".repeat(199));
                fs::write(&path, format!("{titles}{}", table.replace(',', delimiter))).unwrap();
                for declared in [false, true] {
                    if declared {
                        fs::write(&sidecar, r#"{"id":"Integer"}"#).unwrap();
                    }
                    for sample in [None, Some(1), Some(2048)] {
                        let error = Database::open_folder_with_sample(&temp.0, sample)
                            .err()
                            .unwrap_or_else(|| panic!("loaded {titles:?} {delimiter:?} {tail:?}"))
                            .to_string();
                        assert!(
                            error.contains("T.csv")
                                && error.contains(&format!("record {}", title_records + 1))
                                && error.contains("3 fields"),
                            "{error}"
                        );
                    }
                }
                fs::remove_file(&sidecar).unwrap();
            }
        }
    }
}

#[test]
fn csv_title_check_keeps_single_column_files() {
    let temp = TempDir::new();
    for (contents, values) in [
        ("note\n\"a, b\"\n\"c, d\"\n", vec!["a, b", "c, d"]),
        ("note\n\"1,234\"\n\"5,678\"\n", vec!["1,234", "5,678"]),
        // Uneven unquoted punctuation does not look like a table.
        (
            "note\nhello, world\nplain\na, b, c\n",
            vec!["a, b, c", "hello, world", "plain"],
        ),
        ("note\nx\ny\n", vec!["x", "y"]),
        // Semicolons and bars alone do not make a table.
        (
            "note\nbuy milk; eggs\ncall Ann; Bob\n",
            vec!["buy milk; eggs", "call Ann; Bob"],
        ),
        ("note\na|b\nc|d\n", vec!["a|b", "c|d"]),
    ] {
        fs::write(temp.0.join("T.csv"), contents).unwrap();
        for sample in [None, Some(1)] {
            let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
            let expected: Vec<_> = values.iter().map(|value| json!({"note": value})).collect();
            assert_eq!(db.run("T | order by note").unwrap(), expected, "{contents}");
        }
    }
}

#[test]
fn bad_csv_registration_keeps_siblings_queryable_and_retains_the_failure() {
    use std::process::Command;
    let temp = TempDir::new();
    fs::write(temp.0.join("Good.csv"), "id\n00501\n").unwrap();
    for invalid in [b"".as_slice(), b"id\n\xff\n", b"id,price\n1,2\n3,4,5\n"] {
        fs::write(temp.0.join("Bad.csv"), invalid).unwrap();
        let cli = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_santaql"))
                .arg(&temp.0)
                .args(args)
                .output()
                .unwrap()
        };
        let scan = cli(&["--scan"]);
        assert!(scan.status.success() && String::from_utf8_lossy(&scan.stderr).contains("Bad.csv"));
        let good = cli(&["-q", "Good"]);
        assert!(good.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&good.stdout).unwrap(),
            json!([{"id":"00501"}])
        );
        for query in ["Bad", "Good | join Bad [b] on b.id == id"] {
            let bad = cli(&["-q", query]);
            assert!(!bad.status.success() && bad.stdout.is_empty());
            let stderr = String::from_utf8_lossy(&bad.stderr);
            assert!(
                stderr.starts_with("santaql: ")
                    && stderr.lines().count() == 1
                    && stderr.contains("Bad.csv")
                    && !stderr.contains("warning"),
                "{stderr}"
            );
        }
    }
}

#[test]
fn json_accepts_one_initial_utf8_bom_with_inference_and_sidecars() {
    let temp = TempDir::new();
    fs::write(temp.0.join("A.json"), "\u{feff}[{\"id\":1}]").unwrap();
    fs::write(temp.0.join("L.jsonl"), "\u{feff}{\"id\":2}\n{\"id\":3}\n").unwrap();
    fs::write(temp.0.join("Good.csv"), "id\n00501\n").unwrap();
    for sample in [None, Some(1)] {
        let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
        assert_exact_rows(&db, "A", r#"[{"id":1}]"#);
        assert_exact_rows(&db, "L | order by id", r#"[{"id":2},{"id":3}]"#);
        assert_exact_rows(&db, "Good", r#"[{"id":"00501"}]"#);
    }
    fs::write(temp.0.join("A.schema.json"), r#"{"id":"Integer"}"#).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&db, "A", r#"[{"id":1}]"#);
}

#[test]
fn sampled_json_unresolved_types_and_booleans_reject_incompatible_late_values() {
    let temp = TempDir::new();
    let first = r#"{"id":1,"v":null,"nested":{"score":null},"items":[]}"#;
    let later = r#"{"id":2,"v":1.7,"nested":{"score":1.7},"items":[1.7]}"#;
    for (filename, body) in [
        ("T.json", format!("[{first},{later}]")),
        ("T.jsonl", format!("{first}\n{later}\n")),
    ] {
        let path = temp.0.join(filename);
        fs::write(&path, body).unwrap();
        let full = Database::open_folder(&temp.0).unwrap();
        assert_exact_rows(&full, "T | filter v == 2", "[]");
        let sampled = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
        for query in [
            "T | filter v == 2",
            "T | filter v is not null { v, m:v*2 }",
            "T { nested }",
            "T { items }",
        ] {
            let error = sampled.run(query).unwrap_err().to_string();
            assert!(
                error.contains(filename) && error.contains("full inference"),
                "{query}: {error}"
            );
        }
        fs::remove_file(path).unwrap();
    }
    for (body, valid) in [
        (r#"[{"ok":false},{"ok":2}]"#, false),
        (r#"[{"ok":2},{"ok":false}]"#, false),
        (r#"[{"ok":false},{"ok":null},{"ok":true}]"#, true),
        (r#"[{"v":null},{"v":null}]"#, true),
    ] {
        fs::write(temp.0.join("T.json"), body).unwrap();
        let db = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
        if valid {
            assert!(db.run("T").is_ok());
        } else {
            let error = db.run("T").unwrap_err().to_string();
            assert!(error.contains("T.json") && error.contains("ok"), "{error}");
        }
    }
}

#[test]
fn json_rejects_duplicate_keys_across_readers_and_nested_objects() {
    let temp = TempDir::new();
    for raw in [
        r#"[{"id":1},{"id":2,"id":3}]"#,
        r#"[{"id":1,"tax":0.5},{"id":2,"id":3,"tax":0.5}]"#,
        r#"[{"id":1,"o":{"x":9}},{"id":2,"o":{"x":9,"x":20}}]"#,
        r#"[{"id":1,"a":[]},{"id":2,"a":[[{"x":9,"\u0078":20}]]}]"#,
    ] {
        fs::write(temp.0.join("T.json"), raw).unwrap();
        for sample in [None, Some(1)] {
            let error = match Database::open_folder_with_sample(&temp.0, sample) {
                Ok(db) => db.run("T | filter id == 1 { id }").unwrap_err(),
                Err(error) => error,
            }
            .to_string();
            assert!(
                error.contains("T.json") && error.contains("duplicate key"),
                "{error}"
            );
        }
    }
    fs::write(
        temp.0.join("T.json"),
        r#"[{"id":1,"a":{"x":9},"b":{"x":20}},{"id":2,"a":{"x":42}}]"#,
    )
    .unwrap();
    let db = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
    assert_exact_rows(
        &db,
        "T | order by id",
        r#"[{"id":1,"a":{"x":9},"b":{"x":20}},{"id":2,"a":{"x":42},"b":null}]"#,
    );
}

#[test]
fn decimal_by_integer_uses_scaled_units_and_matches_an_exact_oracle() {
    use std::fmt::Write;

    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    let max = 10_i128.pow(38) - 1;
    let mut pairs = vec![
        (max, 1),
        (-max, -1),
        (max, i64::MIN),
        (-max, i64::MAX),
        (1, 2),
        (-1, 2),
        (1, -2),
        (1, 3),
        (17, 9),
        (0, -2),
    ];
    let mut seed = 293418_u64;
    for i in 0..128 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let units = i128::from(seed as i64) * i128::from(i + 1);
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        pairs.push((units, (seed as i64) | 1));
    }

    fn spelling(units: u128, negative: bool) -> String {
        let sign = if negative && units != 0 { "-" } else { "" };
        format!(
            "{sign}{}.{:09}",
            units / 1_000_000_000,
            units % 1_000_000_000
        )
    }

    let mut records = String::from("id,price,qty\n");
    for (id, (units, qty)) in pairs.iter().enumerate() {
        writeln!(
            records,
            "{id},{},{qty}",
            spelling(units.unsigned_abs(), *units < 0)
        )
        .unwrap();
    }
    writeln!(records, "{},,0", pairs.len()).unwrap();
    writeln!(records, "{},1.0,", pairs.len() + 1).unwrap();
    fs::write(&path, &records).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let plan = db.plan("T { id, x:price/qty } | order by id").unwrap();
    let sql = db.sql(&plan).unwrap();
    assert!(
        sql.contains(" // ") && !sql.contains("string_split"),
        "{sql}"
    );
    let rows = db.execute(&plan).unwrap();
    assert_eq!(rows.len(), pairs.len() + 2);
    for (row, (units, qty)) in rows.iter().zip(&pairs) {
        let divisor = u128::from(qty.unsigned_abs());
        let rounded = (2 * units.unsigned_abs() + divisor) / (2 * divisor);
        let expected: Value =
            serde_json::from_str(&spelling(rounded, (*units < 0) != (*qty < 0))).unwrap();
        assert_eq!(row["x"], expected, "{units} / {qty}");
    }
    assert!(rows[pairs.len()..].iter().all(|row| row["x"].is_null()));

    writeln!(records, "{},1.0,0", pairs.len() + 2).unwrap();
    fs::write(path, records).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T { x:price/qty } | limit 1").unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
}

#[test]
fn runtime_integer_quotient_overflow_has_a_santaql_diagnostic() {
    let temp = TempDir::new();
    fs::write(temp.0.join("T.csv"), "x\n-9223372036854775808\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let error = db.run("T { q:x // -1 }").unwrap_err();
    assert!(
        error.to_string().contains("Overflow in Integer quotient"),
        "{error}"
    );
}

#[test]
fn csv_quoted_empty_and_unquoted_missing_are_both_null() {
    let temp = TempDir::new();
    fs::write(temp.0.join("T.csv"), "id,note\n1,\"\"\n2,\n3,Hi\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&db, "T | filter note == ''", "[]");
    assert_exact_rows(
        &db,
        "T | filter note is null { id } | order by id",
        r#"[{"id":1},{"id":2}]"#,
    );
    assert_exact_rows(&db, "T | stats { n:count(note) }", r#"[{"n":1}]"#);
}

#[test]
fn cli_exits_quietly_when_the_stdout_reader_closes() {
    use std::process::{Command, Stdio};

    let temp = TempDir::new();
    fs::write(temp.0.join("T.csv"), format!("id\n{}", "1\n".repeat(10000))).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_santaql"))
        .arg(&temp.0)
        .args(["-q", "T"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn sampled_json_guard_applies_to_nested_leaves_and_default_sample_size() {
    let temp = TempDir::new();
    for (file, body, field) in [
        (
            "Nested.json",
            r#"[{"o":{"x":null}},{"o":{"x":1.7}}]"#,
            "o.x",
        ),
        ("Items.jsonl", "{\"xs\":[]}\n{\"xs\":[1.7]}\n", "xs[]"),
        (
            "Flags.json",
            r#"[{"o":{"ok":false}},{"o":{"ok":2}}]"#,
            "o.ok",
        ),
    ] {
        let path = temp.0.join(file);
        fs::write(&path, body).unwrap();
        let db = Database::open_folder_with_sample(&temp.0, Some(1)).unwrap();
        let error = db
            .run(path.file_stem().unwrap().to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(file) && error.contains(field) && error.contains("full inference"),
            "{error}"
        );
        fs::remove_file(path).unwrap();
    }
    let path = temp.0.join("Scores.json");
    let front = r#"{"v":null},"#.repeat(2048);
    fs::write(&path, format!("[{front}{{\"v\":10}},{{\"v\":2}}]")).unwrap();
    let mut interactive = Database::new().unwrap();
    interactive.register_sampled_file("Scores", &path).unwrap();
    let query = "Scores | order by v | limit 1";
    let error = interactive.run(query).unwrap_err().to_string();
    assert!(
        error.contains("Scores.json: v") && error.contains("full inference"),
        "{error}"
    );
    let full = Database::open_folder(&temp.0).unwrap();
    assert_exact_rows(&full, query, r#"[{"v":2}]"#);
}

#[test]
fn a_replaced_csv_cannot_resniff_around_a_ragged_record() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    fs::write(&path, "id,price\n1,2\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    fs::write(&path, "id,price\n1,2\n3,4,5\n").unwrap();
    let error = db.run("T { id }").unwrap_err().to_string();
    assert!(
        error.contains("T.csv") && error.contains("record 3: expected 2 fields, found 3"),
        "{error}"
    );
}

#[test]
fn number_literals_are_never_rounded_silently() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("N.csv"),
        "id,x,f\n1,2.5,1e-10\n2,2.5,5e-10\n3,2.5,1.0\n4,2.5,2.5e-7\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("N.schema.json"),
        r#"{"id":"Integer","x":"Decimal","f":"Float"}"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (predicate, ids) in [
        ("f < 0.0000000002", vec![1]),
        ("0.0000000002 > f", vec![1]),
        ("f > 0.0000000004", vec![2, 3, 4]),
        ("f == 0.0000000001", vec![1]),
        ("-f == -0.0000000001", vec![1]),
        ("f > -(0.0000000001)", vec![1, 2, 3, 4]),
        // Trailing zeros do not need more than nine decimal places.
        ("x == 2.500000000000", vec![1, 2, 3, 4]),
    ] {
        let rows = db
            .run(&format!("N | filter {predicate} {{ id }} | order by id"))
            .unwrap();
        let expected: Vec<Value> = ids.into_iter().map(|id| json!({ "id": id })).collect();
        assert_eq!(rows, expected, "{predicate}");
    }
    let rows = db
        .run(
            "N | filter id == 1 { product: f * 0.0000000001, ratio: f / 0.0000000004,
              items: [f, 0.0000000003], call: float(0.00000000025), fixed: x / float(0.0000000004) }",
        )
        .unwrap();
    // The expected values are the same binary64 operations in Rust.
    assert_eq!(rows[0]["product"].as_f64(), Some(1e-10 * 0.0000000001));
    assert_eq!(rows[0]["ratio"].as_f64(), Some(1e-10 / 0.0000000004));
    assert_eq!(rows[0]["items"][1].as_f64(), Some(0.0000000003));
    assert_eq!(rows[0]["call"].as_f64(), Some(0.00000000025));
    assert_eq!(rows[0]["fixed"].as_f64(), Some(2.5 / 0.0000000004));
    for query in [
        "N { y: x / 0.0000000004 }",
        "N { y: id / -0.0000000004 }",
        "N | filter x > 0.0000000004",
        "N { y: 0.0000000001 }",
        "N { y: [x, 0.0000000001] }",
        "N { y: f * (x + 0.0000000001) }",
        "N { y: decimal(1.0000000001) }",
        "N | stats { y: sum(0.0000000001) }",
    ] {
        let error = db.run(query).unwrap_err().to_string();
        assert!(
            error.contains("more than nine decimal places"),
            "{query}: {error}"
        );
    }
    let tiny = format!("N {{ y: f * 0.{}1 }}", "0".repeat(400));
    let error = db.run(&tiny).unwrap_err().to_string();
    assert!(error.contains("out of range for Float"), "{error}");
}

#[test]
fn nanosecond_timestamps_compare_with_dates_outside_their_range() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("D.csv"),
        "id,d\n1,1500-01-01\n2,1969-12-31\n3,2020-01-01\n4,9999-01-01\n5,\n6,infinity\n7,-infinity\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("D.schema.json"),
        r#"{"id":"Integer","d":"Date"}"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (predicate, ids) in [
        ("d < timestamp_ns('2020-01-01')", vec![1, 2, 7]),
        ("d <= timestamp_ns('2020-01-01')", vec![1, 2, 3, 7]),
        (
            "d < timestamp_ns('2020-01-01 00:00:00.000000001')",
            vec![1, 2, 3, 7],
        ),
        (
            "timestamp_ns('1969-12-30 23:59:59.999999999') < d",
            vec![2, 3, 4, 6],
        ),
        ("d == timestamp_ns('1969-12-31')", vec![2]),
        ("d != timestamp_ns('1969-12-31')", vec![1, 3, 4, 6, 7]),
        ("d == timestamp_ns('infinity')", vec![6]),
        ("d > timestamp_ns('-infinity')", vec![1, 2, 3, 4, 6]),
        (
            "timestamp('1500-01-01') < timestamp_ns('2020-01-01') and id == 1",
            vec![1],
        ),
        (
            "timestamp('1969-12-31 23:59:59.999999') < timestamp_ns('1969-12-31 23:59:59.999999001') and id == 1",
            vec![1],
        ),
    ] {
        let rows = db
            .run(&format!("D | filter {predicate} {{ id }} | order by id"))
            .unwrap();
        let expected: Vec<Value> = ids.into_iter().map(|id| json!({ "id": id })).collect();
        assert_eq!(rows, expected, "{predicate}");
    }
}

#[test]
fn whole_numbers_beyond_64_bits_compare_as_decimals() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("N.json"),
        r#"[{"id":9223372036854775807},{"id":9223372036854775808},{"id":-9223372036854775809}]"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (predicate, expected) in [
        (
            "id == 9223372036854775808",
            r#"[{"id":9223372036854775808.000000000}]"#,
        ),
        (
            "id == -9223372036854775809",
            r#"[{"id":-9223372036854775809.000000000}]"#,
        ),
        (
            "id > 9223372036854775807",
            r#"[{"id":9223372036854775808.000000000}]"#,
        ),
    ] {
        assert_exact_rows(&db, &format!("N | filter {predicate}"), expected);
    }
    let long = format!("N | filter id == 1{}", "0".repeat(29));
    let error = db.run(&long).unwrap_err().to_string();
    assert!(error.contains("out of range"), "{error}");
}

#[test]
fn joins_hash_an_equality_beside_computed_conditions() {
    let temp = TempDir::new();
    // Comparing every pair would take about 400 million evaluations.
    let mut children = String::from("id,hid,amt,kind\n");
    for id in 0..40_000 {
        let hid = if id % 10 == 0 {
            String::new()
        } else {
            (id % 10_007).to_string()
        };
        children.push_str(&format!(
            "{id},{hid},{},{}\n",
            id % 9,
            "k".repeat(id % 3 + 1)
        ));
    }
    let parents: String = (0..10_000).map(|id| format!("{id}\n")).collect();
    fs::write(temp.0.join("B.csv"), children).unwrap();
    fs::write(temp.0.join("H.csv"), format!("id\n{parents}")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let connection = Connection::open_in_memory().unwrap();
    let count = |keep: &dyn Fn(usize) -> bool| {
        (0..40_000)
            .filter(|id| id % 10 != 0 && id % 10_007 < 10_000 && keep(*id))
            .count()
    };
    for (condition, matches) in [
        ("length(kind) == 2", count(&|id| id % 3 == 1)),
        ("not (amt > 5)", count(&|id| id % 9 <= 5)),
        ("amt + 1 > 5", count(&|id| id % 9 + 1 > 5)),
    ] {
        for on in [
            format!("hid == h.id and {condition}"),
            format!("{condition} and hid == h.id"),
        ] {
            for (query, expected) in [
                (
                    format!("B | join H [h] on {on} | stats {{ n: count() }}"),
                    json!([{ "n": matches }]),
                ),
                (
                    format!("B | left join H [h] on {on} | stats {{ n: count(), m: count(h.id) }}"),
                    json!([{ "n": 40_000, "m": matches }]),
                ),
                (
                    format!(
                        "H [h] {{ n: length(collect(B | filter {on})) }} | stats {{ n: sum(n) }}"
                    ),
                    json!([{ "n": matches }]),
                ),
            ] {
                let plan = db.plan(&query).unwrap();
                assert_eq!(json!(db.execute(&plan).unwrap()), expected, "{query}");
                let physical: String = connection
                    .query_row(&format!("EXPLAIN {}", db.sql(&plan).unwrap()), [], |row| {
                        row.get(1)
                    })
                    .unwrap();
                assert!(physical.contains("HASH_JOIN"), "{query}: {physical}");
                // Null keys are checked against one row when a condition can fail.
                let loops = physical.contains("BLOCKWISE_NL_JOIN");
                let total = !condition.contains("amt + 1");
                assert!(!(total && loops), "{query}: {physical}");
            }
        }
    }
}

#[test]
fn keyed_conditions_keep_errors_from_null_keys_and_skip_false_ones() {
    let temp = TempDir::new();
    let integers = r#"{"id":"Integer","k":"Integer","v":"Integer"}"#;
    for name in ["L", "R", "None"] {
        fs::write(temp.0.join(format!("{name}.schema.json")), integers).unwrap();
    }
    fs::write(temp.0.join("None.csv"), "id,k,v\n").unwrap();
    let on = "k == r.k and 1 // r.v == 1";
    let first = "1 // r.v == 1 and k == r.k";
    let nested = "k == l.k and 1 // v == 1";
    let run = |left: &str, right: &str| {
        fs::write(temp.0.join("L.csv"), format!("id,k,v\n{left}")).unwrap();
        fs::write(temp.0.join("R.csv"), format!("id,k,v\n{right}")).unwrap();
        let db = Database::open_folder(&temp.0).unwrap();
        [
            format!("L | join R [r] on {on} {{ id }}"),
            format!("L | left join R [r] on {on} {{ id }}"),
            format!("L [l] {{ x: collect(R | filter {nested}) }}"),
            format!("L | join R [r] on {first} {{ id }}"),
            format!("None | join R [r] on {on} {{ id }}"),
            format!("None | join R [r] on {first} {{ id }}"),
            format!("None [l] {{ x: collect(R | filter {nested}) }}"),
        ]
        .map(|query| match db.run(&query) {
            Ok(_) => false,
            Err(error) => {
                assert!(error.to_string().contains("division by zero"), "{error}");
                true
            }
        })
    };
    // A false key skips the division, and a condition placed first does not.
    let skipped = [false, false, false, true, false, false, false];
    assert_eq!(run("1,1,1\n", "1,2,0\n2,1,1\n"), skipped);
    // A null key on either side is not false, so the division still runs.
    let evaluated = [true, true, true, true, false, false, false];
    assert_eq!(run("1,,1\n2,1,1\n", "1,2,0\n"), evaluated);
    assert_eq!(run("1,1,1\n", "1,,0\n2,1,1\n"), evaluated);
    assert_eq!(run("1,1,1\n", "1,1,0\n"), evaluated);
}

#[test]
fn nested_conditions_do_not_run_skipped_branches() {
    let temp = TempDir::new();
    let integers = r#"{"id":"Integer","k":"Integer","v":"Integer"}"#;
    for name in ["L", "R"] {
        fs::write(temp.0.join(format!("{name}.schema.json")), integers).unwrap();
    }
    fs::write(temp.0.join("L.csv"), "id,k,v\n1,1,5\n").unwrap();
    fs::write(temp.0.join("R.csv"), "id,k,v\n1,1,0\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for filter in [
        "k == l.k and (l.v > 1 or 1 // v == 1)",
        "id == 1 and (l.v > 1 or 1 // v == 1)",
        "not (id == 2 and (l.v < 1 or 1 // v == 1))",
    ] {
        let query = format!("L [l] {{ n: length(collect(R | filter {filter})) }}");
        assert_exact_rows(&db, &query, r#"[{"n":1}]"#);
    }
}

#[test]
fn csv_comment_characters_below_the_header_are_data() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    for (contents, expected) in [
        (
            "id,amount\n101,5\n#102,7\n103,9\n",
            r##"[{"id":"101","amount":5},{"id":"#102","amount":7},{"id":"103","amount":9}]"##,
        ),
        // Comment lines above the header are skipped, and nothing else is.
        (
            "# made by x\n\n# again\n\nid,lang\n1,C#\n2,F\n",
            r##"[{"id":1,"lang":"C#"},{"id":2,"lang":"F"}]"##,
        ),
        (
            "# made by x\r\nid,amount\r\n1,5\r\n#2,6\r\n",
            r##"[{"id":"#2","amount":6},{"id":"1","amount":5}]"##,
        ),
        // A note can have as many commas as the header.
        (
            "# Exported Jan 1, by Jon\nid,name\n1,a\n",
            r##"[{"id":1,"name":"a"}]"##,
        ),
        (
            "# Exported Jan 1, by Jon\n\"id\",\"name\"\n\"1\",\"a\"\n",
            r##"[{"id":1,"name":"a"}]"##,
        ),
        (
            "# a, b\n# c, d\nid,name\n1,a\n",
            r##"[{"id":1,"name":"a"}]"##,
        ),
        (
            "# id,amount\n1,5\n2,6\n",
            r##"[{"# id":1,"amount":5},{"# id":2,"amount":6}]"##,
        ),
        // A name can start with the character.
        (
            "#id,amount\n1,5\n#2,6\n3,1\n",
            r##"[{"#id":"#2","amount":6},{"#id":"1","amount":5},{"#id":"3","amount":1}]"##,
        ),
    ] {
        fs::write(&path, contents).unwrap();
        for sample in [None, Some(1), Some(2)] {
            let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
            let key = &db.catalog()["T"][0].name;
            let rows = db.run(&format!("T | order by `{key}`")).unwrap();
            let text = |value: &Value| value.to_string().replace('"', "");
            let expected: Vec<Value> = serde_json::from_str(expected).unwrap();
            assert_eq!(rows.len(), expected.len(), "{contents:?}");
            for row in &expected {
                assert!(
                    rows.iter().any(|found| row
                        .as_object()
                        .unwrap()
                        .iter()
                        .all(|(name, value)| text(&found[name]) == text(value))),
                    "{contents:?}: {rows:?}"
                );
            }
        }
    }
    for unclear in [
        "# name,lang\nAnn,Go\nBob,C\n",
        "# Rows, total\nid,2024\n1,5\n",
    ] {
        fs::write(&path, unclear).unwrap();
        let error = Database::open_folder(&temp.0).err().unwrap().to_string();
        assert!(error.contains("could be a comment"), "{error}");
    }
    // A note below the data is an error rather than a lost line.
    fs::write(&path, "id,amount\n1,5\n2,6\n# total 11\n").unwrap();
    let error = match Database::open_folder(&temp.0) {
        Ok(db) => db.run("T").unwrap_err(),
        Err(error) => error,
    };
    assert!(error.to_string().contains("expected 2 fields"), "{error}");

    // A replaced file must still start with the comment lines being skipped.
    fs::write(&path, "# made by x\nid,amount\n1,5\n2,6\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    fs::write(&path, "# made by x\nid,amount\n1,5\n2,6\n3,7\n").unwrap();
    assert_eq!(db.run("T").unwrap().len(), 3);
    fs::write(&path, "id,amount\n1,5\n2,6\n3,7\n").unwrap();
    let error = db.run("T").unwrap_err().to_string();
    assert!(error.contains("comment lines"), "{error}");
}

#[test]
fn unused_csv_and_json_columns_cannot_fail_a_query() {
    let temp = TempDir::new();
    fs::write(
        temp.0.join("B.csv"),
        "id,long,when\n1,0.12345678901,2024-01-01\n2,3.5,oops\n",
    )
    .unwrap();
    fs::write(temp.0.join("B.schema.json"), r#"{"when":"Date"}"#).unwrap();
    fs::write(
        temp.0.join("J.json"),
        r#"[{"id":1,"long":0.5},{"id":2,"long":0.12345678901}]"#,
    )
    .unwrap();
    fs::write(
        temp.0.join("J.schema.json"),
        r#"{"id":"Integer","long":"Decimal"}"#,
    )
    .unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for name in ["B", "J"] {
        for (query, expected) in [
            ("{ id } | order by id", r#"[{"id":1},{"id":2}]"#),
            ("| stats { n: count() }", r#"[{"n":2}]"#),
            ("| filter id > 1 { id }", r#"[{"id":2}]"#),
        ] {
            assert_exact_rows(&db, &format!("{name} {query}"), expected);
        }
        // Use in any stage still reports the value.
        for query in [
            "",
            "| filter long > 1 { id }",
            "| distinct { id }",
            "| stats { n: count(long) }",
            "{ long } | limit 0",
        ] {
            let error = db.run(&format!("{name} {query}")).unwrap_err().to_string();
            assert!(error.contains("without loss"), "{name} {query}: {error}");
        }
    }
}

#[test]
fn json_fractions_keep_their_exact_value_at_every_length() {
    let temp = TempDir::new();
    let mut values = Vec::new();
    for digits in 1..=27 {
        for scale in 0..=9.min(digits) {
            let text = "1234567890987654321012345678"[..digits].to_owned();
            let (whole, fraction) = text.split_at(digits - scale);
            let whole = if whole.is_empty() { "0" } else { whole };
            let fraction = if scale == 0 { "0" } else { fraction };
            values.push(format!("{whole}.{fraction}"));
            values.push(format!("-{whole}.{fraction}"));
        }
    }
    let rows: Vec<_> = (0..)
        .zip(&values)
        .map(|(id, value)| format!(r#"{{"id":{id},"x":{value},"l":[{{"y":{value}}}]}}"#))
        .collect();
    fs::write(temp.0.join("T.jsonl"), rows.join("\n")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let plan = db.plan("T | order by id { x, y: l[0].y }").unwrap();
    let (output, count) = db.execute_json(&plan).unwrap();
    assert_eq!(count, values.len());
    let found: Vec<_> = output
        .lines()
        .filter_map(|line| line.trim().split_once(": "))
        .map(|(_, value)| value.trim_end_matches(','))
        .collect();
    for (pair, value) in found.chunks(2).zip(&values) {
        let scale = value.split_once('.').unwrap().1.len();
        let expected = format!("{value}{}", "0".repeat(9 - scale));
        assert_eq!(pair, [&expected, &expected], "{value}");
    }
}

#[test]
fn limit_returns_the_first_rows_of_a_file() {
    use std::fmt::Write as _;

    let temp = TempDir::new();
    let mut csv = String::from("id,v\n");
    let mut json = String::new();
    for id in 0..300_000 {
        let v = if id == 299_999 { 0 } else { 1 };
        writeln!(&mut csv, "{id},{v}").unwrap();
        writeln!(&mut json, r#"{{"id":{id},"x":0.5}}"#).unwrap();
    }
    fs::write(temp.0.join("C.csv"), csv).unwrap();
    fs::write(temp.0.join("J.jsonl"), json).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let first: Vec<_> = (0..1000).map(|id| json!({ "id": id })).collect();
    for query in [
        "C { id } | limit 1000",
        "J { id } | limit 1000",
        "C | limit 1000 { id }",
        "C as D D { id } | limit 1000",
    ] {
        for _ in 0..3 {
            assert!(db.run(query).unwrap() == first, "{query}");
        }
    }
    assert_eq!(db.run("C | limit 0").unwrap().len(), 0);
    // An error in a row past the limit is still reported.
    let error = db.run("C { id, r: 1 / v } | limit 1").unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
}

#[test]
fn collect_in_a_condition_works_in_left_joins_and_beside_or() {
    let temp = TempDir::new();
    fs::write(temp.0.join("U.csv"), "id,k\n1,1\n2,2\n3,\n").unwrap();
    fs::write(temp.0.join("V.csv"), "id,k\n7,1\n8,1\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (query, expected) in [
        (
            "U [x] | left join V [v] on x.id == length(collect(V)) { id, v: v.id } | order by id, v",
            r#"[{"id":1,"v":null},{"id":2,"v":7},{"id":2,"v":8},{"id":3,"v":null}]"#,
        ),
        (
            "U [x] | left join V [v] on v.k == x.k and length(collect(V | filter k == x.k)) > 1
             { id, v: v.id } | order by id, v",
            r#"[{"id":1,"v":7},{"id":1,"v":8},{"id":2,"v":null},{"id":3,"v":null}]"#,
        ),
        (
            "U [x] | filter (null or x.k is null) or length(collect(V)) != x.id { id } | order by id",
            r#"[{"id":1},{"id":3}]"#,
        ),
    ] {
        assert_exact_rows(&db, query, expected);
    }
    let nested = "U { z: collect(U [x] | left join V [v] on x.id == length(collect(V)) { id }) }";
    let error = db.run(nested).unwrap_err().to_string();
    assert!(error.contains("left join inside a nested query"), "{error}");
}

#[test]
fn csv_words_stay_text_until_boolean_converts_them() {
    let temp = TempDir::new();
    let path = temp.0.join("T.csv");
    let mut contents = String::from("id,a\n");
    for id in 1..=5000 {
        contents.push_str(&format!("{id},{}\n", ["true", "FALSE"][id % 2]));
    }
    fs::write(&path, &contents).unwrap();
    for sample in [None, Some(2048)] {
        let db = Database::open_folder_with_sample(&temp.0, sample).unwrap();
        assert_exact_rows(&db, "T | filter id == 1", r#"[{"id":1,"a":"FALSE"}]"#);
        assert_exact_rows(
            &db,
            "T | filter boolean(a) | stats { n: count() }",
            r#"[{"n":2500}]"#,
        );
        let error = db.run("T | filter a").unwrap_err().to_string();
        assert!(error.contains("boolean(...)"), "{error}");
    }

    fs::write(
        &path,
        "id,a\n1,t\n2,F\n3,Yes\n4,no\n5,Y\n6,n\n7,1\n8,0\n9,\n10, True \n",
    )
    .unwrap();
    let expected = json!([
        true, false, true, false, true, false, true, false, null, true
    ]);
    let query = "T | order by id | stats { a: collect(boolean(a)) }";
    let values = |db: &Database| {
        let rows = db.run("T { id, b: boolean(a) } | order by id").unwrap();
        Value::from_iter(rows.iter().map(|row| row["b"].clone()))
    };
    let db = Database::open_folder(&temp.0).unwrap();
    assert_eq!(db.run(query).unwrap().len(), 1);
    assert_eq!(values(&db), expected);
    // A declared Boolean reads the same spellings, and converting it again is harmless.
    let sidecar = temp.0.join("T.schema.json");
    fs::write(&sidecar, r#"{"a":"Boolean"}"#).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    assert_eq!(values(&db), expected);
    assert_eq!(db.run("T | filter a").unwrap().len(), 5);

    fs::write(&path, "id,a\n1,true\n2,unknown\n").unwrap();
    for (query, declared) in [("T | filter boolean(a)", false), ("T | filter a", true)] {
        if !declared {
            fs::remove_file(&sidecar).unwrap();
        } else {
            fs::write(&sidecar, r#"{"a":"Boolean"}"#).unwrap();
        }
        let db = Database::open_folder(&temp.0).unwrap();
        let error = db.run(query).unwrap_err().to_string();
        assert!(
            error.contains("expected true or false") && error.contains("unknown"),
            "{error}"
        );
    }
    let error = db.plan("T { b: boolean(id) }").unwrap_err().to_string();
    assert!(error.contains("boolean does not accept Integer"), "{error}");
}

#[test]
fn computed_conditions_hash_keys_in_nested_lists_and_joins() {
    let temp = TempDir::new();
    let mut children = String::from("id,hid,amt,ok\n");
    for id in 0..40_000 {
        let hid = if id % 10 == 0 {
            String::new()
        } else {
            (id % 10_007).to_string()
        };
        children.push_str(&format!("{id},{hid},{},{}\n", id % 9, id % 2 == 0));
    }
    let parents: String = (0..10_000).map(|id| format!("{id},{}\n", id % 5)).collect();
    fs::write(temp.0.join("B.csv"), children).unwrap();
    fs::write(temp.0.join("H.csv"), format!("id,w\n{parents}")).unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    let connection = Connection::open_in_memory().unwrap();
    let count = |keep: &dyn Fn(usize) -> bool| {
        (0..40_000)
            .filter(|id| id % 10 != 0 && id % 10_007 < 10_000 && keep(*id))
            .count()
    };
    let confirmed = count(&|id| id % 2 == 0);
    let large = count(&|id| id % 9 + 1 > 5);
    for (query, expected) in [
        (
            "H [h] { r: [h.w] [x] { n: length(collect(B | filter hid == h.id and boolean(ok))) } }
             | stats { n: sum(r[0].n) }",
            confirmed,
        ),
        (
            "H [h] | expand collect(B | filter hid == h.id and amt + 1 > 5) as q | stats { n: count() }",
            large,
        ),
        (
            "H [h] { id, n: length(collect(B | filter hid + 0 == h.id and amt + 1 > 5)) } | stats { n: sum(n) }",
            large,
        ),
        (
            "B | join H [h] on hid + 0 == h.id and amt + 1 > 5 | stats { n: count() }",
            large,
        ),
        (
            "B | left join H [h] on hid + 0 == h.id and amt + 1 > 5 | stats { n: count(h.id) }",
            large,
        ),
    ] {
        let plan = db.plan(query).unwrap();
        assert_eq!(
            json!(db.execute(&plan).unwrap()),
            json!([{ "n": expected }]),
            "{query}"
        );
        let physical: String = connection
            .query_row(&format!("EXPLAIN {}", db.sql(&plan).unwrap()), [], |row| {
                row.get(1)
            })
            .unwrap();
        assert!(physical.contains("HASH_JOIN"), "{query}: {physical}");
    }
}

#[test]
fn held_conditions_raise_only_when_the_original_order_reaches_them() {
    let temp = TempDir::new();
    let integers = r#"{"id":"Integer","k":"Integer","v":"Integer"}"#;
    for name in ["L", "R", "None"] {
        fs::write(temp.0.join(format!("{name}.schema.json")), integers).unwrap();
    }
    fs::write(temp.0.join("None.csv"), "id,k,v\n").unwrap();
    let run = |left: &str, right: &str| {
        fs::write(temp.0.join("L.csv"), format!("id,k,v\n{left}")).unwrap();
        fs::write(temp.0.join("R.csv"), format!("id,k,v\n{right}")).unwrap();
        let db = Database::open_folder(&temp.0).unwrap();
        [
            "L [l] { x: [1] [i] { c: collect(R | filter k == l.k and 1 // v == 1) } }",
            "L [l] { x: [l.k] [i] { c: collect(R | filter k == i and 1 // v == 1) } }",
            "L [l] | filter length(collect(R | filter k == l.k and 1 // v == 1)) > 0",
            "L | join R [r] on k == 1 // r.v and r.id > 0 and v + r.v > 0",
            "None | join R [r] on 1 // r.v == 1",
        ]
        .map(|query| match db.run(query) {
            Ok(_) => false,
            Err(error) => {
                assert!(error.to_string().contains("division by zero"), "{error}");
                true
            }
        })
    };
    // The false key skips the division. A failing join key is always reached.
    assert_eq!(
        run("1,1,1\n", "1,2,0\n"),
        [false, false, false, true, false]
    );
    assert_eq!(run("1,1,1\n", "1,1,0\n"), [true, true, true, true, false]);
    // A null key does not skip it, but a null list item has no projection.
    assert_eq!(run("1,,1\n", "1,2,0\n"), [true, false, true, true, false]);
    assert_eq!(run("", "1,1,0\n"), [false; 5]);

    // A row whose computed value failed is returned once, by one branch.
    fs::write(temp.0.join("L.csv"), "id,k,v\n1,1,5\n").unwrap();
    fs::write(temp.0.join("R.csv"), "id,k,v\n1,1,0\n").unwrap();
    let db = Database::open_folder(&temp.0).unwrap();
    for (query, expected) in [
        (
            "L [l] { n: length(collect(R | filter not (id == 2 and (l.v < 1 or 1 // v == 1)))) }",
            r#"[{"n":1}]"#,
        ),
        // Nothing pairs with the parent, so its condition is never reached.
        (
            "L [l] { n: length(collect(None | filter 1 // (l.v - 5) == 1 and l.id > 0)) }",
            r#"[{"n":0}]"#,
        ),
    ] {
        assert_exact_rows(&db, query, expected);
    }
}
