-- Sum assignments and shipments separately before joining to the original line.
WITH sales AS (
    SELECT * FROM read_json_auto('examples/shopify/data/Order.json')
    WHERE cancelledAt IS NULL
      AND createdAt >= TIMESTAMP '2026-12-01 00:00:00'
      AND createdAt <  TIMESTAMP '2026-12-15 00:00:00'
),
assigned AS (
    SELECT o.id AS order_id, f.lineItem.id AS line_id,
           count(*) AS allocations, sum(f.totalQuantity) AS allocated,
           sum(f.remainingQuantity) AS remaining
    FROM sales o
    CROSS JOIN UNNEST(o.fulfillmentOrders.nodes) AS work(fo)
    CROSS JOIN UNNEST(fo.lineItems.nodes) AS lines(f)
    WHERE fo.status <> 'CANCELLED'
    GROUP BY order_id, line_id
),
sent AS (
    SELECT o.id AS order_id, f.lineItem.id AS line_id,
           count(*) AS parcels, sum(f.quantity) AS shipped
    FROM sales o
    CROSS JOIN UNNEST(o.fulfillments) AS shipments(s)
    CROSS JOIN UNNEST(s.fulfillmentLineItems.nodes) AS lines(f)
    WHERE s.status = 'SUCCESS'
    GROUP BY order_id, line_id
)
SELECT o.name AS orderName, line.id AS lineId, line.variant.id AS variantId,
       line.sku, line.currentQuantity AS ordered,
       a.allocations, a.allocated, s.parcels, s.shipped, a.remaining,
       a.allocated = line.currentQuantity
       AND a.remaining = line.unfulfilledQuantity
       AND a.remaining + CASE WHEN s.line_id IS NULL THEN 0 ELSE s.shipped END
           = line.currentQuantity AS balanced
FROM sales o
CROSS JOIN UNNEST(o.lineItems.nodes) AS lines(line)
LEFT JOIN assigned a ON a.order_id = o.id AND a.line_id = line.id
LEFT JOIN sent s ON s.order_id = o.id AND s.line_id = line.id
ORDER BY orderName, lineId;
