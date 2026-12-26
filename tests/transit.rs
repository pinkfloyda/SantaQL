#![cfg(feature = "duckdb-backend")]

use std::path::Path;

use duckdb::Connection;
use santaql::duckdb_backend::Database;
use serde_json::Value;

// Compare the full ordered results, including every nested line contribution.
fn compare(query: &str, sql: &str) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/transit/data");
    let mut actual = Database::open_folder(&data).unwrap().run(query).unwrap();
    let sql = sql.replace("$data", &data.to_str().unwrap().replace('\'', "''"));
    let conn = Connection::open_in_memory().unwrap();
    let mut stmt = conn
        .prepare(&format!("SELECT to_json(r)::VARCHAR FROM ({sql}) r"))
        .unwrap();
    let mut expected: Vec<Value> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect();
    assert!(!expected.is_empty());
    // Row ranking is explicit, but the collected breakdown has no sort key.
    for row in actual.iter_mut().chain(&mut expected) {
        if let Some(lines) = row.get_mut("byLine") {
            lines
                .as_array_mut()
                .unwrap()
                .sort_by_cached_key(Value::to_string);
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn terminal_reliability_excludes_missing_arrivals_from_the_denominator() {
    compare(
        include_str!("../examples/transit/reliability.santaql"),
        "WITH arrivals AS (
            SELECT l.name AS line, c.actual - c.planned AS delay, c.riders
            FROM read_parquet('$data/Trips.parquet') t
            JOIN read_csv_auto('$data/Lines.csv') l USING (route)
            CROSS JOIN UNNEST(t.calls) u(c) WHERE c.stop = 'end'
        )
        SELECT line, count(*) AS scheduled, count(delay) AS observed,
            count(*) - count(delay) AS missing, countif(delay >= 5) AS late,
            (100 * countif(delay < 5) / count(delay))::DECIMAL(38,9) AS onTimePct,
            sum(delay * riders) AS riderMinutes, max(delay) AS worst
        FROM arrivals GROUP BY line ORDER BY riderMinutes DESC",
    );
}

#[test]
fn hourly_disruptions_match_a_seven_day_window() {
    compare(
        include_str!("../examples/transit/disruptions.santaql"),
        "WITH hourly AS (
            SELECT t.day, c.planned // 60 AS hr, l.name AS line,
                   sum((c.actual - c.planned) * c.riders) AS mins
            FROM read_parquet('$data/Trips.parquet') t
            JOIN read_csv_auto('$data/Lines.csv') l USING (route)
            CROSS JOIN UNNEST(t.calls) u(c) WHERE c.stop = 'hub'
            GROUP BY t.day, hr, line
        ), compared AS (
            SELECT *, lag(mins, 7) OVER (PARTITION BY hr, line ORDER BY day) AS prior
            FROM hourly
        )
        SELECT day, hr AS hour, sum(mins) AS current, sum(prior) AS previous,
            sum(mins - prior) AS extra,
            list(struct_pack(line := line, extra := mins - prior)) AS byLine
        FROM compared WHERE prior IS NOT NULL GROUP BY day, hr
        ORDER BY extra DESC, day, hr LIMIT 3",
    );
}

#[test]
fn transfers_match_the_first_reachable_later_departure() {
    compare(
        include_str!("../examples/transit/connections.santaql"),
        "WITH hub AS (
            SELECT day, slot, route, c.actual AS arrival, c.departure AS dep
            FROM read_parquet('$data/Trips.parquet') t
            CROSS JOIN UNNEST(t.calls) u(c) WHERE c.stop = 'hub'
        ), paths AS (
            SELECT inbound, p.outbound, p.minutes FROM read_json_auto('$data/Walks.jsonl') w
            CROSS JOIN UNNEST(w.paths) u(p)
        ), attempts AS (
            SELECT t.*, a.arrival + p.minutes AS ready, b.dep AS target
            FROM read_parquet('$data/Transfers.parquet') t JOIN paths p USING (inbound, outbound)
            JOIN hub a ON (a.day,a.slot,a.route) = (t.day,t.slot,t.inbound)
            JOIN hub b ON (b.day,b.slot,b.route) = (t.day,t.slot,t.outbound)
        ), waits AS (
            SELECT x.*, (
                SELECT dep FROM hub h WHERE h.day = x.day AND h.route = x.outbound
                AND h.slot > x.slot AND h.dep >= x.ready ORDER BY dep LIMIT 1
            ) AS next_dep FROM attempts x
        )
        SELECT a.name AS fromLine, b.name AS toLine, sum(riders) AS attempted,
            sum(riders) FILTER (ready > target) AS missed,
            sum(riders) FILTER (ready BETWEEN target + 1 AND target + 2) AS withinTwo,
            sum((next_dep - ready) * riders) FILTER (ready > target) AS waitMinutes,
            countif(ready > target AND next_dep IS NULL) AS unservedGroups
        FROM waits
        JOIN read_csv_auto('$data/Lines.csv') a ON a.route = inbound
        JOIN read_csv_auto('$data/Lines.csv') b ON b.route = outbound
        GROUP BY a.name, b.name ORDER BY waitMinutes DESC, fromLine, toLine",
    );
}
