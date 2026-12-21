#!/usr/bin/env python3
"""Collect Criterion estimates into bench-results/criterion.{json,md}.

Usage: python scripts/criterion_summary.py [target/criterion]
Reports the median point estimate and its 95% CI for every benchmark.
"""
import json
import pathlib
import sys

root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "target/criterion")
rows = []
for est in sorted(root.glob("**/new/estimates.json")):
    bench = est.parent.parent.relative_to(root).as_posix()
    if bench.startswith("report"):
        continue
    m = json.loads(est.read_text())["median"]
    rows.append({"bench": bench, "median_ns": m["point_estimate"],
                 "ci95_low_ns": m["confidence_interval"]["lower_bound"],
                 "ci95_high_ns": m["confidence_interval"]["upper_bound"]})


def fmt(ns):
    for unit, div in (("s", 1e9), ("ms", 1e6), ("µs", 1e3)):
        if ns >= div:
            return f"{ns / div:.3g} {unit}"
    return f"{ns:.3g} ns"


out = pathlib.Path("bench-results")
out.mkdir(exist_ok=True)
(out / "criterion.json").write_text(json.dumps(rows, indent=2), encoding="utf-8")
md = ["| benchmark | median | 95% CI |", "|---|---:|---:|"]
md += [f"| `{r['bench']}` | {fmt(r['median_ns'])} | {fmt(r['ci95_low_ns'])} – {fmt(r['ci95_high_ns'])} |" for r in rows]
(out / "criterion.md").write_text("\n".join(md) + "\n", encoding="utf-8")
print(f"{len(rows)} benchmarks -> {out}/criterion.json, {out}/criterion.md")
