#![cfg(feature = "duckdb-backend")]

use duckdb::Connection;
use santaql::duckdb_backend::Database;
use serde_json::{Value, json};
use std::path::Path;

fn shop() -> Database {
    Database::open_folder(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shopify/data"))
        .unwrap()
}

// Read the original nodes independently of SantaQL's catalog and SQL translator.
fn sql(query: &str) -> Vec<Value> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shopify/data");
    let query = query.trim().trim_end_matches(';').replace(
        "examples/shopify/data",
        &data.to_str().unwrap().replace('\'', "''"),
    );
    let db = Connection::open_in_memory().unwrap();
    let mut stmt = db
        .prepare(&format!("SELECT to_json(r)::VARCHAR FROM ({query}) AS r"))
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect()
}

#[test]
fn stockouts_match_named_states_across_all_locations() {
    let rows = shop()
        .run(include_str!("../examples/shopify/stockouts.santaql"))
        .unwrap();
    assert_eq!(rows, sql(include_str!("../examples/shopify/stockouts.sql")));
    assert_eq!(
        rows,
        [
            json!({"location":"Chicago","product":"Trail Pack","variant":"Black","sku":"PACK-BLK","available":0,"committed":4,"incoming":6}),
            json!({"location":"Reno","product":"Trail Pack","variant":"Sand","sku":"PACK-SND","available":0,"committed":0,"incoming":3}),
        ]
    );
}

#[test]
fn forecast_matches_sql_and_keeps_the_variant_without_a_sku() {
    let rows = shop()
        .run(include_str!("../examples/shopify/forecast.santaql"))
        .unwrap();
    assert_eq!(rows, sql(include_str!("../examples/shopify/forecast.sql")));
    // This fixture has no commitments outside the selected orders.
    assert_eq!(
        rows.iter()
            .map(|row| row["openUnits"].as_i64().unwrap())
            .sum::<i64>(),
        9
    );
    assert_eq!(rows.len(), 6);
    assert_eq!(rows.iter().filter(|r| r["sku"].is_null()).count(), 2);
    let balances: Vec<_> = rows
        .iter()
        .map(|r| r["balance7"].as_i64().unwrap())
        .collect();
    assert_eq!(balances, [-9, -3, -3, -1, 5, 8]);
}

#[test]
fn reconciliation_keeps_unshipped_lines_and_avoids_multiplication() {
    let rows = shop()
        .run(include_str!("../examples/shopify/reconcile.santaql"))
        .unwrap();
    assert_eq!(rows, sql(include_str!("../examples/shopify/reconcile.sql")));
    assert_eq!(rows.len(), 33);
    assert!(rows.iter().all(|r| r["balanced"] == true));
    let total = |field: &str| rows.iter().filter_map(|r| r[field].as_i64()).sum::<i64>();
    assert_eq!(
        (
            total("ordered"),
            total("allocated"),
            total("shipped"),
            total("remaining")
        ),
        (58, 58, 49, 9)
    );
    let split = rows
        .iter()
        .find(|r| r["orderName"] == "#1014" && r["sku"] == "PACK-BLK")
        .unwrap();
    assert_eq!(split["allocations"], 2);
    assert_eq!(split["parcels"], 3);
    assert_eq!(split["shipped"], 4);
    assert_eq!(split["remaining"], 2);
    assert_eq!(rows.iter().filter(|r| r["shipped"].is_null()).count(), 3);
}

#[test]
fn shipment_trace_keeps_assigned_and_actual_locations_separate() {
    let rows = shop()
        .run(include_str!("../examples/shopify/trace.santaql"))
        .unwrap();
    assert_eq!(rows, sql(include_str!("../examples/shopify/trace.sql")));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["shipments"], json!([]));
    assert_eq!(rows[1]["variant"], "Black");
    assert_eq!(
        rows[1]["assignments"],
        json!([
            {"location":"Chicago","units":4,"openUnits":2},
            {"location":"Reno","units":2,"openUnits":0}
        ])
    );
    assert_eq!(
        rows[1]["shipments"],
        json!([
            {"location":"Chicago","units":1,"parcel":"gid://shopify/Fulfillment/101411"},
            {"location":"Chicago","units":1,"parcel":"gid://shopify/Fulfillment/101412"},
            {"location":"Reno","units":2,"parcel":"gid://shopify/Fulfillment/101421"}
        ])
    );
}

#[test]
fn each_shipped_line_links_to_the_original_order_variant_and_assignment() {
    let rows = shop().run(
        "Product | expand variants.nodes as v
         { variantId: v.id, itemId: v.inventoryItem.id } as Variants
         Order | expand lineItems.nodes as line
         | join Variants [v] on line.variant.id == v.variantId
         { orderId: id, lineId: line.id, itemId: v.itemId } as Originals
         Order | expand fulfillmentOrders.nodes as fo
         | expand fo.fulfillments.nodes as sent
         | expand fo.lineItems.nodes as l
         | join Originals [o] on o.orderId == id and l.lineItem.id == o.lineId
         { orderId: id, workId: fo.id, parcelId: sent.id,
           lineId: l.lineItem.id, locationId: fo.assignedLocation.location.id,
           inventoryMatches: l.inventoryItemId == o.itemId } as Assignments
         Order | expand fulfillments as parcel
         | expand parcel.fulfillmentOrders.nodes as work
         | expand parcel.fulfillmentLineItems.nodes as part
         | left join Assignments [a] on id == a.orderId and work.id == a.workId
             and parcel.id == a.parcelId and part.lineItem.id == a.lineId
         { matched: a.inventoryMatches and a.locationId == parcel.location.id, units: part.quantity }
         | stats { parts: count(), units: sum(units), checks: collect(matched) }"
    ).unwrap();
    // Includes the older order, which has one line of 16 units.
    assert_eq!(rows[0]["units"], 65);
    assert_eq!(rows[0]["parts"], 33);
    assert_eq!(rows[0]["checks"], json!(vec![true; 33]));
}
