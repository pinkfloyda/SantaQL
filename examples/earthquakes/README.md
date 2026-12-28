# Earthquakes and their reports

[Rank earthquakes by magnitude](reports.santaql) and keep each event's ShakeMap products and “Did You Feel It?” response summaries in separate nested lists. Dot navigation reads the event properties, and `coordinates[2]` reads depth in kilometers. A missing report category yields `null`, while its other categories remain available.

```sh
./target/debug/santaql --data examples/earthquakes/data examples/earthquakes/reports.santaql
python3 examples/earthquakes/check.py ./target/debug/santaql
```

The 12-event fixture includes the magnitude 7.4 earthquake near Hualien, Taiwan, which has one ShakeMap and three felt-response products in this snapshot. Another event in the fixture has a ShakeMap and no felt-response product. The response counts are per product.

## Source

Credit the U.S. Geological Survey. The [catalog query](https://earthquake.usgs.gov/fdsnws/event/1/query?format=geojson&starttime=2024-04-01&endtime=2024-04-08&minmagnitude=5.5&eventtype=earthquake&orderby=time-asc) selects earthquakes of magnitude 5.5 or greater for the week beginning April 1, 2024 (UTC). [Earthquakes.json](data/Earthquakes.json) retains selected metadata from the linked [GeoJSON event details](https://earthquake.usgs.gov/earthquakes/feed/v1.0/geojson_detail.php), preserving coordinates and product order. The fixture converts the source strings for maximum intensity and response count to numbers. It excludes report files, images, and maps.
