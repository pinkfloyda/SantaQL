# Transit reliability

These examples use synthetic data for 14 days of service on four lines. Run the three queries from the repository root after building SantaQL.

```sh
for query in reliability connections disruptions; do
    ./target/release/santaql --data examples/transit/data "examples/transit/$query.santaql"
done
```

## How to read the results

- [Terminal reliability](reliability.santaql) considers an arrival late at five minutes or more. It excludes 45 missing readings from the on-time denominator. Passenger-minutes equal delay in minutes multiplied by the number of riders at the stop.
- [Missed transfers](connections.santaql) adds walking time to each actual arrival. Reaching the platform at the departure minute counts as making the train. For each missed connection, the query finds the earliest reachable departure in a later slot that day. The wait starts when riders reach the platform. The query reports groups without a later departure separately. The `withinTwo` count describes how many riders arrived one or two minutes too late. It does not model the effects of holding trains.
- [Hourly disruptions](disruptions.santaql) compares each hub arrival hour in week two with the same hour seven days earlier. Positive changes mean more passenger-minutes of delay. The result ranks the three largest increases and lists each line's contribution. The generator deliberately adds delays on day 10 from 07:00 to 09:00 and day 12 from 15:00 to 16:00.

## Inputs

| File | Contents |
| --- | --- |
| Trips.parquet | 2,688 trips with nested hub and terminal readings. Each line has 48 daily slots at 15-minute intervals starting at 06:00. Times are minutes from midnight. |
| Transfers.parquet | 5,264 groups, each identified by day, slot, inbound line and outbound line. Each group targets the same slot on the other line. The last slot is available for missed transfers. |
| Walks.jsonl | Walking times for eight directed platform pairs. |
| Lines.csv | Route numbers and display names. |

The Parquet files are included. To regenerate them, run [make_parquet.sql](make_parquet.sql) in DuckDB from this directory. The generator uses DuckDB's hash function, so values can vary across engine versions. The [integration tests](../../tests/transit.rs) compare the ordered output of each example with independently written SQL on the same files.
