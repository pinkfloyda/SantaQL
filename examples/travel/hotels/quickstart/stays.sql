WITH Bookings AS (
    SELECT * FROM read_csv_auto(
        'examples/travel/hotels/quickstart/data/Booking.csv'
    )
)
SELECT h.name,
    ARRAY(
        SELECT struct_pack(
            kind := r.kind,
            stays := ARRAY(
                SELECT struct_pack(
                    id := b.id, nights := b.nights, cost := b.nights * r.nightly
                )
                FROM Bookings b
                WHERE b.hotelId = h.id AND b.kind = r.kind AND b.confirmed
                ORDER BY b.id
            )
        )
        FROM unnest(h.rooms) WITH ORDINALITY AS room(r, pos)
        ORDER BY pos
    ) AS rooms
FROM read_json_auto('examples/travel/hotels/quickstart/data/Hotel.json') h
ORDER BY h.name;
