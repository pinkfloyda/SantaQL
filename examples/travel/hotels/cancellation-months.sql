WITH Monthly AS (
    SELECT hotel, arrival_date_year AS year, arrival_date_month AS month,
        count(*) AS bookings, sum(is_canceled) AS canceled
    FROM read_parquet('examples/travel/hotels/data/Hotels.parquet')
    GROUP BY hotel, year, month
    QUALIFY row_number() OVER (
        PARTITION BY hotel ORDER BY canceled DESC, year, month
    ) <= 3
)
SELECT hotel,
    list(
        struct_pack(year := year, month := month,
            bookings := bookings, canceled := canceled)
        ORDER BY canceled DESC, year, month
    ) AS topMonths
FROM Monthly
GROUP BY hotel
ORDER BY hotel;
