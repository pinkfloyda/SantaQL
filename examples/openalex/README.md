# Paper authors and affiliations

Which institutions are listed for each author of a paper? [The query](affiliations.santaql) reads nested OpenAlex records from JSON and looks up each institution by its ROR ID in a CSV register. It returns one row per paper, with authors in byline order and affiliations in source order. A missing registry record produces `registry: null` inside the original affiliation. An author with no institution in the source keeps an empty list.

Run from the repository root with a built SantaQL executable.

```sh
./target/debug/santaql --data examples/openalex/data examples/openalex/affiliations.santaql
python3 examples/openalex/check.py ./target/debug/santaql
```

The three-paper fixture has 15 authorships and five distinct ROR IDs. The tests check row and author order, multiple and repeated affiliations, empty lists, and a deliberately removed registry row. An empty list describes the OpenAlex source record.

## Sources

- [Works.json](data/Works.json) keeps work IDs, titles, author display names, and institution names and ROR IDs from three OpenAlex records. The fixture uses [Attention Is All You Need](https://api.openalex.org/works/W2626778328), [BERT](https://api.openalex.org/works/W2963341956), and [A Quick Introduction to Version Control with Git and GitHub](https://api.openalex.org/works/W2270443308). [OpenAlex data license](https://help.openalex.org/access/pricing/)
- [Institutions.csv](data/Institutions.csv) keeps the ROR ID and display name and the city and country code of the single location in each sampled record. Source records are available through the ROR v2 API by ID. ROR metadata is CC0 and location data is from GeoNames under CC BY 4.0. [ROR API](https://ror.readme.io/docs/rest-api) · [ROR data license](https://ror.readme.io/docs/data-dump) · [GeoNames](https://www.geonames.org/)
