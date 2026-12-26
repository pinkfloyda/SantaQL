#![cfg(feature = "duckdb-backend")]

use std::path::{Path, PathBuf};

use duckdb::Connection;
use santaql::duckdb_backend::Database;
use serde_json::{Value, json};

fn data(dataset: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/travel")
        .join(dataset)
        .join("data")
}

fn sql(folder: &Path, query: &str) -> Vec<Value> {
    let path = folder.to_str().unwrap().replace('\'', "''");
    let query = query.replace("$data", &path);
    let connection = Connection::open_in_memory().unwrap();
    let mut statement = connection
        .prepare(&format!("SELECT to_json(r)::VARCHAR FROM ({query}) AS r"))
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}

#[test]
fn airline_itinerary_keeps_ticket_boundaries_and_resolves_flights() {
    let db = Database::open_folder(data("airline")).unwrap();
    assert_eq!(
        db.run(include_str!("../examples/travel/airline/itinerary.santaql"))
            .unwrap(),
        [json!({"ref":"1FMC7Z","byTicket":[[151,508],[2068,2186]],"legs":4})],
    );
    assert_eq!(
        db.run(include_str!(
            "../examples/travel/airline/flight-details.santaql"
        ))
        .unwrap(),
        [json!({
            "ref": "1FMC7Z",
            "tickets": [
                {"outbound": true, "legs": [
                    {"cabin": "Economy", "route": "PG0120"},
                    {"cabin": "Economy", "route": "PG0117"},
                ]},
                {"outbound": false, "legs": [
                    {"cabin": "Economy", "route": "PG0118"},
                    {"cabin": "Economy", "route": "PG0119"},
                ]},
            ],
        })],
    );
}

#[test]
fn airline_counts_and_fares_reconcile_with_source_records() {
    let folder = data("airline");
    let db = Database::open_folder(&folder).unwrap();
    assert_eq!(
        db.run(include_str!(
            "../examples/travel/airline/ticket-legs.santaql"
        ))
        .unwrap(),
        [
            json!({"legs":1,"tickets":951}),
            json!({"legs":2,"tickets":169}),
            json!({"legs":3,"tickets":72}),
            json!({"legs":4,"tickets":32}),
        ],
    );
    let fares = db
        .run(include_str!(
            "../examples/travel/airline/cabin-fares.santaql"
        ))
        .unwrap();
    assert_eq!(
        fares,
        sql(
            &folder,
            "
        SELECT leg.cabin, count(*) AS segments, sum(leg.fareCents) AS fareCents
        FROM read_json_auto('$data/Booking.json') b
        CROSS JOIN UNNEST(b.tickets) AS tickets(t)
        CROSS JOIN UNNEST(t.legs) AS legs(leg)
        JOIN read_json_auto('$data/Flight.json') f ON f.id = leg.flightId
        GROUP BY leg.cabin ORDER BY segments DESC, leg.cabin"
        )
    );
    assert_eq!(
        fares
            .iter()
            .map(|row| row["segments"].as_i64().unwrap())
            .sum::<i64>(),
        1633,
    );
    assert_eq!(
        db.run(include_str!("../examples/travel/airline/reconcile.santaql"))
            .unwrap(),
        [json!({"bookings":500,"low":0,"high":0})],
    );
}

#[test]
fn nyc_route_delays_match_duckdb_and_exclude_missing_measurements() {
    let folder = data("nycflights");
    let db = Database::open_folder(&folder).unwrap();
    assert_eq!(
        db.run("Flights | stats { flights: count(), measured: count(arr_delay) }")
            .unwrap(),
        [json!({"flights":336776,"measured":327346})],
    );
    let rows = db
        .run(include_str!(
            "../examples/travel/nycflights/route-delays.santaql"
        ))
        .unwrap();
    assert_eq!(
        rows,
        sql(
            &folder,
            "
        SELECT origin, dest, count(*) AS observed, avg(arr_delay)::DECIMAL(38,9) AS meanDelay,
               max(arr_delay) AS worst
        FROM read_parquet('$data/Flights.parquet')
        WHERE arr_delay IS NOT NULL
        GROUP BY origin, dest HAVING count(*) >= 1000
        ORDER BY meanDelay DESC, origin, dest LIMIT 5"
        )
    );
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["origin"], "EWR");
    assert_eq!(rows[0]["dest"], "RIC");
    assert_eq!(rows[0]["observed"], 1615);
}

#[test]
fn hotel_cancellation_rates_match_duckdb_and_keep_all_bookings() {
    let folder = data("hotels");
    let rows = Database::open_folder(&folder)
        .unwrap()
        .run(include_str!(
            "../examples/travel/hotels/cancellations.santaql"
        ))
        .unwrap();
    assert_eq!(
        rows,
        sql(
            &folder,
            "
        SELECT hotel, count(*) AS bookings, sum(is_canceled) AS canceled,
               (sum(is_canceled) * 100 / count(*))::DECIMAL(38,9) AS cancelPct
        FROM read_parquet('$data/Hotels.parquet')
        GROUP BY hotel ORDER BY cancelPct DESC"
        )
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["bookings"], 79330);
    assert_eq!(rows[0]["canceled"], 33102);
    assert_eq!(rows[1]["bookings"], 40060);
    assert_eq!(rows[1]["canceled"], 11122);
}
