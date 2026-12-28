-- Run from the repository root and set the variables to the input CSV paths.
COPY (
    SELECT origin, dest, carrier, arr_delay::BIGINT AS arr_delay,
           dep_delay::BIGINT AS dep_delay, month, time_hour
    FROM read_csv_auto(getvariable('flights_csv'), nullstr = ['', 'NA'],
                       types = {'time_hour': 'VARCHAR'})
) TO 'examples/travel/nycflights/data/Flights.parquet' (FORMAT PARQUET, COMPRESSION ZSTD);

COPY (
    SELECT origin, month, time_hour, visib::DECIMAL(8,3) AS visib
    FROM read_csv_auto(getvariable('weather_csv'), nullstr = ['', 'NA'],
                       types = {'time_hour': 'VARCHAR'})
) TO 'examples/travel/nycflights/data/Weather.parquet' (FORMAT PARQUET, COMPRESSION ZSTD);

COPY (
    SELECT hotel, is_canceled, lead_time, arrival_date_year, arrival_date_month
    FROM read_csv_auto(getvariable('hotels_csv'), nullstr = 'NULL')
) TO 'examples/travel/hotels/data/Hotels.parquet' (FORMAT PARQUET, COMPRESSION ZSTD);
