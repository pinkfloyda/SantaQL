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


values = [rounded(Decimal(i) / 3) for i in range(args.rows)]
queries = {
    "control": ("T | stats { m: avg(id) }", [{"m": Decimal(args.rows - 1) / 2}]),
    "project": ("T { x: id / 3 } | limit 5", [{"x": x} for x in values[:5]]),
    "aggregate": ("T | stats { m: avg(id / 3) }", [{"m": rounded(sum(values) / args.rows)}]),
}
times = {key: [] for key in queries}
print(subprocess.check_output([cli, "--version"], text=True).strip(), args.rows, "rows")
with tempfile.TemporaryDirectory() as folder:
    with (Path(folder) / "T.csv").open("w", encoding="utf8") as f:
        f.write("id\n")
        f.writelines(f"{i}\n" for i in range(args.rows))
    for repeat in range(args.runs + 1):
        for name, (query, expected) in queries.items():
            start = perf_counter()
            out = subprocess.check_output([cli, folder, "-q", query], timeout=60)
            elapsed = (perf_counter() - start) * 1000
            result = json.loads(out, parse_float=Decimal)
            # An unordered limit may choose any five distinct rows.
            if name == "project":
                observed = [row["x"] for row in result]
                valid = len(observed) == len(set(observed)) == 5 and set(observed) <= set(values)
            else:
                valid = result == expected
            if not valid:
                raise SystemExit(f"Wrong result for {query}: {result!r}")
            if repeat:
                times[name].append(elapsed)
ms = {k: median(v) for k, v in times.items()}
failed = []
for name, t in ms.items():
    ratio = t / ms["control"]
    print(f"{name}: {t:.1f} ms ({ratio:.1f}x control)")
    if ratio > args.ratio and t - ms["control"] > args.extra_ms:
        failed.append(name)
if failed:
    raise SystemExit("Investigate per-row division cost: " + ", ".join(failed))
