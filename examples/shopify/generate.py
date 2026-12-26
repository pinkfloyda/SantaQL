"""Regenerate synthetic Shopify Admin GraphQL nodes. No credentials or network."""
import json
from collections import Counter
from pathlib import Path

DATA = Path(__file__).parent / "data"


def gid(kind, number):
    return f"gid://shopify/{kind}/{number}"


def ref(kind, number):
    return {"id": gid(kind, number)}


def nodes(rows):
    return {"nodes": rows}


locations = [dict(ref("Location", i), name=name, isActive=True)
             for i, name in [(1, "Chicago"), (2, "Reno")]]
# Variant title, SKU, available units by location, incoming units by location.
catalog = {
    1: ("Black", "PACK-BLK", [0, 12], [6, 0]),
    2: ("Sand", "PACK-SND", [2, 0], [0, 3]),
    3: ("Steel", None, [10, 3], [0, 0]),
    4: ("Blue", "CUP-BLU", [5, 5], [0, 0]),
}
products = []
for pid, title, variants in [(1, "Trail Pack", [1, 2]), (2, "Camp Cup", [3, 4])]:
    products.append(dict(ref("Product", pid), title=title, variants=nodes([
        dict(ref("ProductVariant", v), title=catalog[v][0], sku=catalog[v][1],
             inventoryItem=ref("InventoryItem", 100 + v)) for v in variants
    ])))

committed = Counter()
orders = []


def order(number, date, allocations, cancelled=False):
    """Each location maps variants to (assigned units, units per shipment)."""
    oid = ref("Order", number)
    created = date + "T08:00:00Z"
    assigned, outstanding = Counter(), Counter()
    work, shipments = [], []
    for loc, parts in allocations.items():
        fo = ref("FulfillmentOrder", number * 10 + loc)
        lines = []
        parcels = {}
        for v, (qty, sent) in parts.items():
            line = ref("LineItem", number * 10 + v)
            left = qty - sum(sent)
            assert left >= 0
            assigned[v] += qty
            outstanding[v] += left
            if cancelled:
                continue
            committed[v, loc] += left
            lines.append(dict(ref("FulfillmentOrderLineItem", number * 100 + loc * 10 + v),
                              lineItem=line, inventoryItemId=gid("InventoryItem", 100 + v),
                              totalQuantity=qty, remainingQuantity=left))
            for part, units in enumerate(sent, 1):
                parcel = number * 100 + loc * 10 + part
                parcels.setdefault(parcel, []).append(dict(
                    ref("FulfillmentLineItem", parcel * 10 + v), lineItem=line, quantity=units))
        if cancelled:
            continue
        status = "IN_PROGRESS" if parcels else "OPEN"
        if all(row["remainingQuantity"] == 0 for row in lines):
            status = "CLOSED"
        work.append(dict(fo, order=oid, status=status,
                         assignedLocation={"location": ref("Location", loc)},
                         lineItems=nodes(lines),
                         fulfillments=nodes([ref("Fulfillment", p) for p in parcels])))
        for p, entries in parcels.items():
            shipments.append(dict(ref("Fulfillment", p), status="SUCCESS", order=oid,
                                  location=ref("Location", loc), fulfillmentOrders=nodes([fo]),
                                  fulfillmentLineItems=nodes(entries)))
    items = [dict(ref("LineItem", number * 10 + v), variant=ref("ProductVariant", v),
                  sku=catalog[v][1], quantity=qty, currentQuantity=0 if cancelled else qty,
                  unfulfilledQuantity=0 if cancelled else outstanding[v])
             for v, qty in assigned.items()]
    orders.append(dict(oid, name=f"#{number}", createdAt=created,
                       cancelledAt=date + "T09:00:00Z" if cancelled else None,
                       lineItems=nodes(items), fulfillmentOrders=nodes(work), fulfillments=shipments))


for day in range(1, 14):
    shipment = day != 13
    parts = {1: (2, [2] if shipment else []), 2: (1, [1] if shipment else [])}
    if day % 3 == 0:
        parts[3] = (2, [2])
    order(1000 + day, f"2026-12-{day:02}", {1 if day % 2 else 2: parts})

# One line split across locations. Two Chicago parcels share a fulfillment order.
order(1014, "2026-12-14", {
    1: {1: (4, [1, 1]), 2: (2, [1])},
    2: {1: (2, [2]), 3: (3, [])},
})
# Exclusion controls for the date window and cancellation filter.
order(1015, "2026-12-11", {1: {4: (20, [])}}, cancelled=True)
order(1000, "2026-11-30", {2: {4: (16, [16])}})

inventory = []
for v, (_, sku, available, incoming) in catalog.items():
    item = ref("InventoryItem", 100 + v)
    levels = []
    for loc in (1, 2):
        sellable = available[loc - 1]
        held = committed[v, loc]
        states = [("available", sellable), ("committed", held),
                  ("on_hand", sellable + held), ("incoming", incoming[loc - 1])]
        if loc == 2:
            states.reverse()  # Select states by name, never by their list index.
        levels.append(dict(id=gid("InventoryLevel", 500 + loc) + f"?inventory_item_id={100 + v}",
                           item=item, location=ref("Location", loc),
                           quantities=[dict(name=k, quantity=n) for k, n in states]))
    inventory.append(dict(item, sku=sku, tracked=True, variants=nodes([ref("ProductVariant", v)]),
                          inventoryLevels=nodes(levels)))

DATA.mkdir(exist_ok=True)
for name, rows in [("Location", locations), ("Product", products),
                   ("InventoryItem", inventory), ("Order", orders)]:
    text = json.dumps(rows, indent=2) if name != "Order" else (
        "[\n" + ",\n".join(json.dumps(r, separators=(",", ":")) for r in rows) + "\n]")
    (DATA / f"{name}.json").write_text(text + "\n")
