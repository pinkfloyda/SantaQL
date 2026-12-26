-- Run from the repository root. Forecast 7 days from 14 complete UTC days.
WITH demand AS (
    SELECT fo.assignedLocation.location.id AS location_id,
           line.inventoryItemId AS item_id,
           sum(line.totalQuantity) AS demand14,
           sum(line.remainingQuantity) AS openUnits
    FROM read_json_auto('examples/shopify/data/Order.json') o
    CROSS JOIN UNNEST(o.fulfillmentOrders.nodes) AS work(fo)
    CROSS JOIN UNNEST(fo.lineItems.nodes) AS lines(line)
    WHERE o.cancelledAt IS NULL
      AND o.createdAt >= TIMESTAMP '2026-12-01 00:00:00'
      AND o.createdAt <  TIMESTAMP '2026-12-15 00:00:00'
      AND fo.status <> 'CANCELLED'
    GROUP BY location_id, item_id
),
stock AS (
    SELECT l.name AS location, p.title AS product, v.title AS variant, v.sku,
           i.id AS item_id, l.id AS location_id, q.quantity AS available
    FROM read_json_auto('examples/shopify/data/Product.json') p
    CROSS JOIN UNNEST(p.variants.nodes) AS variants(v)
    JOIN read_json_auto('examples/shopify/data/InventoryItem.json') i
      ON i.id = v.inventoryItem.id
    CROSS JOIN UNNEST(i.inventoryLevels.nodes) AS levels(lvl)
    JOIN read_json_auto('examples/shopify/data/Location.json') l
      ON l.id = lvl.location.id
    CROSS JOIN UNNEST(lvl.quantities) AS quantities(q)
    WHERE i.tracked AND l.isActive AND q.name = 'available'
)
SELECT location, product, variant, sku, demand14, openUnits, available,
       (demand14 + 1) // 2 AS forecast7,
       available - forecast7 AS balance7
FROM stock JOIN demand USING (location_id, item_id)
ORDER BY balance7, location, variant;
