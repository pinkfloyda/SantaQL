-- Run from the repository root and set both variables to the input CSV paths.
COPY (
    SELECT origin, dest, carrier, arr_delay::BIGINT AS arr_delay
    FROM read_csv_auto(getvariable('flights_csv'), nullstr = ['', 'NA'])
) TO 'examples/travel/nycflights/data/Flights.parquet' (FORMAT PARQUET, COMPRESSION ZSTD);

COPY (
    SELECT hotel, is_canceled, lead_time, arrival_date_year, arrival_date_month
    FROM read_csv_auto(getvariable('hotels_csv'), nullstr = 'NULL')
) TO 'examples/travel/hotels/data/Hotels.parquet' (FORMAT PARQUET, COMPRESSION ZSTD);
