-- Build two independent Lists for each line. Keep lines without shipments.
WITH selected AS (
    SELECT * FROM read_json_auto('examples/shopify/data/Order.json')
    WHERE name = '#1014'
),
locations AS (
    SELECT id, name FROM read_json_auto('examples/shopify/data/Location.json')
),
catalog AS (
    SELECT p.title AS product, v.title AS variant, v.id AS variant_id
    FROM read_json_auto('examples/shopify/data/Product.json') p
    CROSS JOIN UNNEST(p.variants.nodes) AS variants(v)
),
work AS (
    SELECT o.id AS order_id, f.lineItem.id AS line_id,
           list(struct_pack(location := l.name, units := f.totalQuantity,
                            openUnits := f.remainingQuantity) ORDER BY l.name) AS assignments
    FROM selected o
    CROSS JOIN UNNEST(o.fulfillmentOrders.nodes) AS orders(fo)
    CROSS JOIN UNNEST(fo.lineItems.nodes) AS lines(f)
    JOIN locations l ON l.id = fo.assignedLocation.location.id
    GROUP BY order_id, line_id
),
sent AS (
    SELECT o.id AS order_id, f.lineItem.id AS line_id,
           list(struct_pack(parcel := s.id, location := l.name,
                            units := f.quantity) ORDER BY s.id) AS shipments
    FROM selected o
    CROSS JOIN UNNEST(o.fulfillments) AS shipments(s)
    CROSS JOIN UNNEST(s.fulfillmentLineItems.nodes) AS lines(f)
    JOIN locations l ON l.id = s.location.id
    WHERE s.status = 'SUCCESS'
    GROUP BY order_id, line_id
)
SELECT o.name AS orderName, c.product, c.variant, line.quantity AS ordered,
       coalesce(w.assignments, []) AS assignments,
       coalesce(s.shipments, []) AS shipments
FROM selected o
CROSS JOIN UNNEST(o.lineItems.nodes) AS lines(line)
LEFT JOIN catalog c ON c.variant_id = line.variant.id
LEFT JOIN work w ON w.order_id = o.id AND w.line_id = line.id
LEFT JOIN sent s ON s.order_id = o.id AND s.line_id = line.id
ORDER BY product, variant;
