-- Run in examples/transit with DuckDB. Times are minutes from midnight.
CREATE TEMP TABLE timetable AS
SELECT day, slot, route, 360 + 15 * slot AS scheduled,
       (hash(day, slot, route, 'delay') % 6)::INTEGER
       + CASE WHEN day = 10 AND slot BETWEEN 4 AND 11 AND route = 2 THEN 11
              WHEN day = 12 AND slot BETWEEN 36 AND 39 AND route IN (0, 3) THEN 8
              ELSE 0 END AS delay,
       60 + (hash(day, slot, route, 'load') % 60)::INTEGER
       + CASE WHEN slot BETWEEN 4 AND 11 OR slot BETWEEN 36 AND 43 THEN 90 ELSE 0 END AS riders
FROM range(1,15) d(day), range(48) s(slot), range(4) r(route);

COPY (
    SELECT day, slot, route, [
        {stop:'hub', planned:scheduled, actual:scheduled + delay,
         departure:scheduled + 6 + greatest(0, delay - 2), riders:riders},
        {stop:'end', planned:scheduled + 24,
         actual:CASE WHEN hash(day,slot,route,'sensor') % 53 <> 0 THEN
             scheduled + 24 + greatest(0, delay - 2 + (hash(day,slot,route,'run') % 5)::INTEGER) END,
         departure:NULL, riders:riders - 35}
    ] AS calls
    FROM timetable ORDER BY day, slot, route
) TO 'data/Trips.parquet' (FORMAT PARQUET);

-- For each inbound trip, two groups aim for the same slot on other lines.
-- Reserve the last departure for passengers who missed the preceding one.
COPY (
    SELECT day, slot, route AS inbound, (route + offset_id) % 4 AS outbound,
           2 + (hash(day,slot,route,offset_id) % 14)::INTEGER AS riders
    FROM timetable, range(1,3) t(offset_id)
    WHERE slot < 47 ORDER BY day, slot, inbound, outbound
) TO 'data/Transfers.parquet' (FORMAT PARQUET);
