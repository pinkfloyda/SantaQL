"""Create compact booking and flight fixtures from the Postgres Pro 2025 demo."""

import argparse
import gzip
import json
from decimal import Decimal
from itertools import islice
from pathlib import Path

DATA = Path(__file__).resolve().parent / "data"


def table(dump, name):
    prefix = f"COPY bookings.{name} ("
    with gzip.open(dump, "rt", encoding="utf-8") as source:
        for line in source:
            if line.startswith(prefix) and line.rstrip().endswith("FROM stdin;"):
                break
        else:
            raise ValueError(f"Missing COPY block for {name}")
        for line in source:
            if line.rstrip() == r"\.":
                return
            yield line.rstrip("\n").split("\t")
        raise ValueError(f"Incomplete COPY block for {name}")


def cents(value):
    return int(Decimal(value) * 100)


def write_rows(name, rows):
    # One compact JSON record per line, inside a JSON array.
    with (DATA / f"{name}.json").open("w", encoding="utf-8") as target:
        target.write("[\n")
        for index, row in enumerate(rows):
            if index:
                target.write(",\n")
            target.write(json.dumps(row, separators=(",", ":")))
        target.write("\n]\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dump", type=Path, help="demo-20250901-3m.sql.gz")
    args = parser.parse_args()
    bookings = {
        ref: {"ref": ref, "totalCents": cents(total), "tickets": []}
        for ref, _, total in islice(table(args.dump, "bookings"), 500)
    }

    tickets = {}
    for number, ref, _, _, outbound in table(args.dump, "tickets"):
        if ref in bookings:
            ticket = {"outbound": outbound == "t", "legs": []}
            tickets[number] = ticket
            bookings[ref]["tickets"].append(ticket)

    flight_ids = set()
    for ticket, flight, cabin, fare in table(args.dump, "segments"):
        if ticket in tickets:
            flight_id = int(flight)
            tickets[ticket]["legs"].append(
                {"flightId": flight_id, "cabin": cabin, "fareCents": cents(fare)}
            )
            flight_ids.add(flight_id)

    flights = [
        {"id": int(flight), "route": route, "status": status, "departure": departure}
        for flight, route, status, departure, *_ in table(args.dump, "flights")
        if int(flight) in flight_ids
    ]
    departures = {flight["id"]: flight["departure"] for flight in flights}
    for ticket in tickets.values():
        ticket["legs"].sort(key=lambda leg: (departures[leg["flightId"]], leg["flightId"]))

    DATA.mkdir(exist_ok=True)
    write_rows("Booking", bookings.values())
    write_rows("Flight", flights)


if __name__ == "__main__":
    main()
