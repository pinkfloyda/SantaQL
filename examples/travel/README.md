# Travel examples

Run these examples from the repository root after building SantaQL. The included fixtures work offline.

```sh
cargo build --locked
./target/debug/santaql --data examples/travel/airline/data examples/travel/airline/flight-details.santaql
./target/debug/santaql --data examples/travel/nycflights/data examples/travel/nycflights/route-delays.santaql
./target/debug/santaql --data examples/travel/nycflights/data examples/travel/nycflights/departure-visibility.santaql
./target/debug/santaql --data examples/travel/hotels/data examples/travel/hotels/cancellations.santaql
cargo test --locked --test travel
```

## Airline reservations

The fixture contains 500 bookings, 1,224 tickets, 1,633 flight segments, and 849 referenced flights. Each booking nests its tickets and each ticket nests its legs, ordered by scheduled departure. A leg links to a separate flight by ID.

| Query | What to look for |
|---|---|
| [Itinerary](airline/itinerary.santaql) | Recursive dot navigation returns `[[151, 508], [2068, 2186]]` for booking `1FMC7Z`. `length(flatten(tickets.legs))` counts four legs. |
| [Flight details](airline/flight-details.santaql) | List projections preserve ticket boundaries. A correlated query looks up the route for each leg. |
| [Ticket legs](airline/ticket-legs.santaql) | Grouping by a computed key gives 951 tickets with one leg, 169 with two, 72 with three, and 32 with four. |
| [Fares by cabin](airline/cabin-fares.santaql) | Two expansions and an inner join link 1,633 segments to flight records. |
| [Reconciliation](airline/reconcile.santaql) | A second aggregation checks that the minimum and maximum differences between booking totals and segment fares are both zero. |

The flight details query returns routes `PG0120` and `PG0117` on the outbound ticket, and `PG0118` and `PG0119` on the return ticket. The lookup uses `collect(...)[0]` on a unique flight ID.

### Compare the itinerary across languages

The [SantaQL](airline/flight-details.santaql), [DuckDB SQL](airline/flight-details.sql), and [AsterixDB SQL++](airline/flight-details.sqlpp) versions return the same fields with the same ticket and leg order. The DuckDB query reads the two JSON files from the repository root. SQL++ uses the same JSON records loaded into datasets named `Booking` and `Flight`.

```sh
duckdb < examples/travel/airline/flight-details.sql
```

To run the SQL++ version, start an [AsterixDB sample cluster](https://asterixdb.apache.org/docs/0.9.9/ncservice.html). From the repository root, send the dataset definitions, JSON records, and SELECT to the local query service.

```sh
python3 - <<'PY' | curl --fail-with-body --silent --show-error \
    --data-urlencode 'statement@-' http://127.0.0.1:19002/query/service
from pathlib import Path

folder = Path("examples/travel/airline")
statements = []
for dataset, key, kind in [("Booking", "ref", "string"), ("Flight", "id", "bigint")]:
    records = (folder / "data" / f"{dataset}.json").read_text()
    statements.extend([
        f"CREATE TYPE {dataset}Row AS OPEN {{{key}: {kind}}};",
        f"CREATE DATASET {dataset}({dataset}Row) PRIMARY KEY {key};",
        f"INSERT INTO {dataset} (SELECT VALUE item FROM {records} AS item);",
    ])
statements.append((folder / "flight-details.sqlpp").read_text())
print("\n".join(statements))
PY
```

After loading the datasets, run the standalone SELECT in the query editor or through the [query API](https://asterixdb.apache.org/docs/0.9.9/api.html).

## NYC flight delays

[Route delays](nycflights/route-delays.santaql) groups flights by origin and destination, keeps routes with at least 1,000 measured arrivals, and returns the five highest mean delays. It scans all 336,776 flights. Of those, 327,346 have a measured arrival delay. Newark to Richmond ranks first at 25.82 minutes across 1,615 measured arrivals.

[Destinations by airport](nycflights/destinations-by-airport.santaql) counts the same measured arrivals and uses `collect` to keep the three busiest destinations in an ordered List for each departure airport. The top destinations are ORD from EWR (5,828), LAX from JFK (11,159), and ATL from LGA (10,041). The rankings were checked against an independent count from the upstream CSV.

[Departure visibility](nycflights/departure-visibility.santaql) joins July 2013 departures from JFK to weather by scheduled UTC hour, after selecting JFK in both inputs. It uses flights with a recorded departure delay and a matching visibility reading.

| Recorded visibility | Departures | Mean departure delay |
|---|---:|---:|
| Below 3 miles | 196 | 12.73 min |
| 3 miles or more | 9,616 | 23.99 min |

## Hotel cancellations

[Cancellation months](hotels/cancellation-months.santaql) groups the published hotel booking records by scheduled arrival month and returns the three months with the most cancellations inside each hotel record. The [DuckDB SQL](hotels/cancellation-months.sql) and [AsterixDB SQL++](hotels/cancellation-months.sqlpp) queries return the same ordered lists.

The [hotel stays](hotels/quickstart/stays.santaql) quickstart uses a small sample of JSON hotel rooms and CSV bookings. The [DuckDB SQL](hotels/quickstart/stays.sql) and [AsterixDB SQL++](hotels/quickstart/stays.sqlpp) versions preserve room order and empty lists.

Run the DuckDB queries from the repository root. For AsterixDB, load the quickstart inputs into datasets named `Hotel` and `Booking`, using `id` as the primary key for both. Import `nights` as an integer and `confirmed` as a Boolean. For cancellation months, export `Hotels.parquet` to JSON Lines and load it into `Hotels`, using a generated primary key to retain every booking. See the [AsterixDB SQL++ manual](https://asterixdb.apache.org/docs/0.9.9/sqlpp/manual.html) for the LOAD statement.

[Cancellations](hotels/cancellations.santaql) uses all 119,390 bookings. It groups by hotel, sums the 0/1 cancellation flag, and calculates the percentage in a separate projection.

| Hotel | Bookings | Cancellations | Rate |
|---|---:|---:|---:|
| City Hotel | 79,330 | 33,102 | 41.73% |
| Resort Hotel | 40,060 | 11,122 | 27.76% |

## Learning path

| To try | Example |
|---|---|
| Read CSV and project fields | `Product { sku, stock }` with `--data examples/data`. Add `\| order by stock desc, sku asc \| limit 2` to rank the rows. |
| Distinct rows | `Product { sku } \| distinct \| order by sku` with `--data examples/data`. The projection makes SKU the entire row. |
| Dot, braces, Lists, and outer aliases | [Canonical order](../order.santaql), then [airline itinerary](airline/itinerary.santaql). |
| List indexing, nested queries, and named relations | [Nested orders](../nested.santaql), then [flight details](airline/flight-details.santaql). |
| Inner joins and multiple List expansions | [Fares by cabin](airline/cabin-fares.santaql). |
| Left joins and multiple file formats | [Mixed-format inventory](../mixed.santaql), with `--data examples/mixed`. |
| Grouped and global statistics | [Route delays](nycflights/route-delays.santaql), [global stock statistics](../stats.santaql), and [booking reconciliation](airline/reconcile.santaql). |
| Numbers, Boolean predicates, aliases, spread, and collection rules | [Expression operators](../../docs/reference.html#expressions) and [Lists](../../docs/reference.html#lists), then the [execution tests](../../tests/duckdb.rs) for null and empty cases. |
| Multi-step operational reports | [Shopify stockouts and fulfillment](../shopify/README.md) and [transit reliability](../transit/README.md). |

Use `--plan` or `--sql` before the query file to inspect the compilation. The [travel tests](../../tests/travel.rs) verify nested List positions and totals, and compare the fares, flight delay, and cancellation reports against direct DuckDB SQL.

## Data provenance and regeneration

- **Airline.** The JSON files adapt the first 500 bookings from the September 2025 three-month demo and retain only their referenced tickets, legs, and flights. The preparation script drops booking timestamps, passenger fields and ticket numbers. Fare amounts and booking totals use integer hundredths of the source currency. The copy blocks are read as data. Run `python3 examples/travel/airline/prepare.py /path/to/demo-20250901-3m.sql.gz`. [Postgres Professional demo and download](https://postgrespro.com/community/demodb) · [MIT license notice](airline/LICENSE)
- **NYC flights.** The Parquet file selects origin, destination, carrier, arrival and departure delay, month, and scheduled hour from the full CSV. Blank and `NA` delays become null. [nycflights13 documentation](https://nycflights13.tidyverse.org/reference/flights.html) · [CC0 package metadata](https://raw.githubusercontent.com/tidyverse/nycflights13/main/DESCRIPTION) · [Rdatasets flight CSV](https://vincentarelbundock.github.io/Rdatasets/csv/nycflights13/flights.csv)
- **NYC weather.** The Parquet file keeps the station, month, timestamp, and visibility from 26,115 hourly observations at JFK, LaGuardia, and Newark. The flight and weather files retain the UTC timestamp strings published by Rdatasets. [Weather data and source](https://nycflights13.tidyverse.org/reference/weather.html) · [Rdatasets weather CSV](https://vincentarelbundock.github.io/Rdatasets/csv/nycflights13/weather.csv)
- **Hotels.** The Parquet file selects hotel, cancellation flag, lead time, arrival year, and arrival month from the full combined CSV. The source is *Hotel booking demand datasets* by Nuno António, Ana de Almeida, and Luís Nunes (2019), distributed under CC BY 4.0. [Original publication](https://pmc.ncbi.nlm.nih.gov/articles/PMC6297060/) · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) · [TidyTuesday CSV](https://raw.githubusercontent.com/rfordatascience/tidytuesday/main/data/2020/2020-02-11/hotels.csv)

To regenerate the Parquet files, download the linked CSVs as `Flights.csv`, `Weather.csv`, and `Hotels.csv`. From the repository root, pipe their paths and the [conversion SQL](prepare_parquet.sql) to the DuckDB CLI.

```sh
{
    printf "%s\n" "SET VARIABLE flights_csv = '/path/to/Flights.csv';"
    printf "%s\n" "SET VARIABLE weather_csv = '/path/to/Weather.csv';"
    printf "%s\n" "SET VARIABLE hotels_csv = '/path/to/Hotels.csv';"
    cat examples/travel/prepare_parquet.sql
} | duckdb
```
