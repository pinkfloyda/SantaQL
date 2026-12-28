SELECT b.ref,
    ARRAY(
        SELECT struct_pack(
            outbound := t.outbound,
            legs := ARRAY(
                SELECT struct_pack(cabin := leg.cabin, route := f.route)
                FROM unnest(t.legs) WITH ORDINALITY AS l(leg, leg_pos)
                LEFT JOIN read_json_auto('examples/travel/airline/data/Flight.json') f
                    ON f.id = leg.flightId
                ORDER BY leg_pos
            )
        )
        FROM unnest(b.tickets) WITH ORDINALITY AS ticket(t, ticket_pos)
        ORDER BY ticket_pos
    ) AS tickets
FROM read_json_auto('examples/travel/airline/data/Booking.json') b
WHERE b.ref = '1FMC7Z';
