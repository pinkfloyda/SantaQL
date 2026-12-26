# Shopify inventory and fulfillment

Run from the repository root. The included synthetic files work offline. No customer information or credentials are needed.

```sh
cargo build --locked
for report in stockouts forecast trace reconcile; do
    ./target/debug/santaql --data examples/shopify/data "examples/shopify/$report.santaql"
done
cargo test --locked --test shopify
```

## Compare with DuckDB SQL

Each standalone SQL file reads the same JSON files from the repository root. The integration tests run these queries with the bundled DuckDB engine and compare each result with SantaQL, including row order and nested List positions.

| Report | SantaQL | Handwritten DuckDB SQL |
|---|---|---|
| Stockouts | [stockouts.santaql](stockouts.santaql) | [stockouts.sql](stockouts.sql) |
| Seven-day forecast | [forecast.santaql](forecast.santaql) | [forecast.sql](forecast.sql) |
| Order reconciliation | [reconcile.santaql](reconcile.santaql) | [reconcile.sql](reconcile.sql) |
| Order #1014 | [trace.santaql](trace.santaql) | [trace.sql](trace.sql) |

If you have the DuckDB CLI, use the first command to run the handwritten forecast. The second prints the SQL that SantaQL generates for the same report.

```sh
duckdb < examples/shopify/forecast.sql
./target/debug/santaql --data examples/shopify/data --sql examples/shopify/forecast.santaql
```

## What the reports check

- [Stockouts](stockouts.santaql) finds tracked inventory at active locations with zero or negative available units. Chicago has no black Trail Packs available, and Reno has no sand Trail Packs. Both have incoming units, but the snapshot has no arrival dates.
- [Forecast](forecast.santaql) estimates next week's demand by location and variant. It uses allocated quantities on eligible orders, including units still open. The six pairs with demand in the window appear below. The blue Camp Cup has no qualifying demand and is excluded from this report. The stockout query still checks its inventory.
- [Shipment trace](trace.santaql) reconstructs the assignments and shipments for order `#1014` as separate Lists. The black pack line was assigned four units in Chicago and two in Reno. Chicago shipped one unit twice. Reno shipped two units once. Two units remain open in Chicago.
- [Reconciliation](reconcile.santaql) totals assignments and shipments separately before joining on order and line IDs. This prevents multiplying the two assignments by the three shipments. The 14 eligible orders have 33 lines and 58 units, with 49 shipped and nine open. Three lines have no successful shipment. Their shipment fields remain null. A missing assignment produces an unknown balance check, which the tests treat as a failure.

## Seven-day scenario

The snapshot is taken at midnight UTC on December 15, 2026. The input window is December 1–14, inclusive, using order creation time. Timestamps use the same fixed-width UTC representation so comparisons work as strings. One cancelled order and one older order are excluded.

| Location | Variant | Demand over 14 days | Open | Available | Next 7 days | Balance |
|---|---|---:|---:|---:|---:|---:|
| Chicago | Trail Pack Black | 18 | 4 | 0 | 9 | −9 |
| Chicago | Trail Pack Sand | 9 | 2 | 2 | 5 | −3 |
| Reno | Trail Pack Sand | 6 | 0 | 0 | 3 | −3 |
| Reno | Camp Cup Steel | 7 | 3 | 3 | 4 | −1 |
| Reno | Trail Pack Black | 14 | 0 | 12 | 7 | +5 |
| Chicago | Camp Cup Steel | 4 | 0 | 10 | 2 | +8 |

The forecast takes half the prior 14 days of assigned units and rounds up per location and item. Negative balances total 16 units before receipts or transfers. Surplus in a different location does not automatically cover a shortage. This baseline assumes stable demand and routing. It excludes lead times, promotions, seasonality, returns and lost sales during outages.

Use [available inventory](https://help.shopify.com/en/manual/products/inventory/fundamentals/inventory-states) directly. Committed units have already been set aside. Subtracting them again would exaggerate shortages. For this fixture alone, all commitments are open order units and there are no other unavailable states. Shopify can also track other reservations and unavailable stock.

## How the files map to Shopify

The [example GraphQL selections](shape.graphql) target the Shopify Admin GraphQL 2026-01 schema. The [generator](generate.py) writes the four root connections' node arrays to separate JSON files. It retains the nested structures. Each file represents assembled nodes, so no outer `data` or page metadata is stored. Run `python3 examples/shopify/generate.py` to regenerate the fixtures. The selections illustrate the requested fields and were not sent to a live shop.

| Root file | Nested paths and keys |
|---|---|
| [Product](data/Product.json) | [Product](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/Product) → `variants.nodes` → [ProductVariant](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/ProductVariant) → `inventoryItem.id`. |
| [InventoryItem](data/InventoryItem.json) | [InventoryItem](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/InventoryItem) contains reverse `variants.nodes` references and `inventoryLevels.nodes`. Each [InventoryLevel](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/InventoryLevel) carries `item.id`, `location.id` and named quantities. Their order varies deliberately. |
| [Location](data/Location.json) | [Location](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/Location) IDs connect inventory levels, assigned work and actual shipments. |
| [Order](data/Order.json) | [Order](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/Order) contains `lineItems.nodes`, `fulfillmentOrders.nodes` and a plain `fulfillments` array. Shopify calls an order line [LineItem](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/LineItem). Its `variant.id` connects to the catalog. |

A [FulfillmentOrder](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/FulfillmentOrder) describes assigned work at `assignedLocation.location.id`. Its [line items](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/FulfillmentOrderLineItem) carry `lineItem.id`, `inventoryItemId`, `totalQuantity` and `remainingQuantity`. A [Fulfillment](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/Fulfillment) records the actual location and links back through `fulfillmentOrders.nodes`. Its [shipment lines](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/FulfillmentLineItem) reference the original `lineItem.id`. In this example each successful fulfillment represents one parcel, and each line occurs at most once per parcel.

Use [Shopify global IDs](https://shopify.dev/docs/api/usage/gids) for joins. Steel has a null SKU. The fixture has one variant per inventory item and every order line has a variant. For live data, check missing or shared mappings, partial visibility, split or moved assignments, and statuses before applying the same sums. The queries assume complete quantity snapshots for both locations.

For live exports, follow [pagination](https://shopify.dev/docs/api/usage/pagination-graphql) for each connection, including nested connections. The small page sizes in the example cover the synthetic children only. Request product, inventory, location and order read access as applicable. [Fulfillment order visibility](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/FulfillmentOrder) depends on the merchant-managed, assigned or third-party fulfillment order scopes. [Order history](https://shopify.dev/docs/api/admin-graphql/2026-01/objects/Order) defaults to the last 60 days. An incomplete export can resemble a missing shipment.

The [integration tests](../../tests/shopify.rs) compare the inventory reports with direct DuckDB SQL, verify the split-line counts, and check that each shipment line resolves through the assignment back to the order, variant and inventory item.
