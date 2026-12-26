-- Run in examples/mixed with DuckDB to regenerate the two example files.
COPY (
    SELECT * FROM (VALUES
        ('O1', 101, [
            {sku: 'A', qty: 2, shipments: [{qty: 1}, {qty: 1}]},
            {sku: 'B', qty: 1, shipments: []}
        ]),
        ('O2', 999, [
            {sku: 'A', qty: 1, shipments: [{qty: 1}]},
            {sku: 'X', qty: 3, shipments: NULL}
        ]),
        ('O3', 102, [{sku: NULL, qty: 2, shipments: [NULL]}, NULL]),
        ('O4', 101, []),
        ('O5', 101, NULL)
    ) AS orders(id, customerId, items)
) TO 'Orders.parquet' (FORMAT PARQUET);

COPY (
    SELECT sku, price::DECIMAL(10,2) AS price
    FROM (VALUES ('A', 12.50), ('B', 7.25), (NULL, 99.00)) AS prices(sku, price)
) TO 'Prices.parquet' (FORMAT PARQUET);
