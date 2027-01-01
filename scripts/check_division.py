"""Run with Python 3.9+ and a release-built SantaQL CLI. No dependencies."""
import argparse
from decimal import Decimal, ROUND_HALF_UP
import json
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from time import perf_counter

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--rows", type=int, default=20000)
parser.add_argument("--runs", type=int, default=3)
parser.add_argument("--ratio", type=float, default=5.0)
parser.add_argument("--extra-ms", type=float, default=150.0)
args = parser.parse_args()
if args.rows < 5 or args.runs < 1:
    parser.error("Use at least 5 rows and 1 run.")
cli = str(args.binary.resolve(strict=True))
unit = Decimal("0.000000001")


def rounded(x):
    return x.quantize(unit, rounding=ROUND_HALF_UP)


def check_fixture(label, folder, inputs, operand, divisor, header, records):
    values = [rounded(value / 3) for value in inputs]
    allowed = set(values)
    ratio = f"{operand} / {divisor}"
    queries = {
        "control": (f"T | stats {{ m: avg({operand}) }}", [{"m": rounded(sum(inputs) / args.rows)}]),
        "project": (f"T {{ x: {ratio} }} | limit 5", None),
        "aggregate": (f"T | stats {{ m: avg({ratio}) }}", [{"m": rounded(sum(values) / args.rows)}]),
    }
    times = {key: [] for key in queries}
    with (folder / "T.csv").open("w", encoding="utf8") as f:
        f.write(header + "\n")
        f.writelines(records)
    for repeat in range(args.runs + 1):
        for name, (query, expected) in queries.items():
            start = perf_counter()
            out = subprocess.check_output([cli, folder, "-q", query], timeout=60)
            elapsed = (perf_counter() - start) * 1000
            result = json.loads(out, parse_float=Decimal)
            if name == "project":
                observed = [row["x"] for row in result]
                valid = len(observed) == len(set(observed)) == 5 and set(observed) <= allowed
            else:
                valid = result == expected
            if not valid:
                raise SystemExit(f"Wrong result for {query}: {result!r}")
            if repeat:
                times[name].append(elapsed)

    control = median(times["control"])
    failed = []
    for name, samples in times.items():
        elapsed = median(samples)
        ratio = elapsed / control
        print(f"{label} {name}: {elapsed:.1f} ms ({ratio:.1f}x control)")
        if ratio > args.ratio and elapsed - control > args.extra_ms:
            failed.append(f"{label} {name}")
    return failed


print(subprocess.check_output([cli, "--version"], text=True).strip(), args.rows, "rows per fixture")
with tempfile.TemporaryDirectory() as folder:
    root = Path(folder)
    integer_folder = root / "integer"
    decimal_folder = root / "decimal"
    integer_folder.mkdir()
    decimal_folder.mkdir()

    integers = [Decimal(i) for i in range(args.rows)]
    prices = [Decimal(i).scaleb(-2) for i in range(args.rows)]
    failed = check_fixture(
        "Integer", integer_folder, integers, "id", "3", "id",
        (f"{i}\n" for i in range(args.rows)),
    )
    failed += check_fixture(
        "Decimal", decimal_folder, prices, "price", "qty", "price,qty",
        (f"{price:.2f},3\n" for price in prices),
    )
    if failed:
        raise SystemExit("Investigate per-row division cost: " + ", ".join(failed))
