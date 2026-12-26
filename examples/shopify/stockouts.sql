-- Run from the repository root. Each level has one entry per requested state.
SELECT l.name AS location, p.title AS product, v.title AS variant, v.sku,
       max(q.quantity) FILTER (WHERE q.name = 'available') AS available,
       max(q.quantity) FILTER (WHERE q.name = 'committed') AS committed,
       max(q.quantity) FILTER (WHERE q.name = 'incoming') AS incoming
FROM read_json_auto('examples/shopify/data/Product.json') p
CROSS JOIN UNNEST(p.variants.nodes) AS variants(v)
JOIN read_json_auto('examples/shopify/data/InventoryItem.json') i
  ON i.id = v.inventoryItem.id
CROSS JOIN UNNEST(i.inventoryLevels.nodes) AS levels(lvl)
JOIN read_json_auto('examples/shopify/data/Location.json') l
  ON l.id = lvl.location.id
CROSS JOIN UNNEST(lvl.quantities) AS quantities(q)
WHERE l.isActive AND i.tracked
GROUP BY lvl.id, v.id, l.name, p.title, v.title, v.sku
HAVING available <= 0 AND committed IS NOT NULL AND incoming IS NOT NULL
ORDER BY l.name, v.sku;
