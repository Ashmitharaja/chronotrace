#!/usr/bin/env python3
"""Build the GitHub Pages site: docs + the benchmark report produced on the CI runner.

Usage: python scripts/build_site.py OUT_DIR   (needs `pip install markdown`)
Reads README.md, BENCHMARKS.md, LIMITATIONS.md, docs/*.md, and, when present,
bench.md (from `ctrace bench`) and bench-results/criterion.md.
"""
import html
import pathlib
import sys

import markdown

out = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "site")
out.mkdir(parents=True, exist_ok=True)

pages = [
    ("index.html", "Overview", "README.md"),
    ("design.html", "Design & wire format", "docs/DESIGN.md"),
    ("benchmarks.html", "Benchmarks (author's machine)", "BENCHMARKS.md"),
    ("ci-report.html", "Benchmark report (CI runner)", "bench.md"),
    ("criterion.html", "Microbenchmarks (CI runner)", "bench-results/criterion.md"),
    ("limitations.html", "Limitations", "LIMITATIONS.md"),
    ("releasing.html", "Releasing", "docs/RELEASING.md"),
]
pages = [p for p in pages if pathlib.Path(p[2]).exists()]

CSS = """
:root{color-scheme:light dark;--fg:#1d1d1f;--bg:#fff;--mut:#6b6b70;--rule:#e4e4e7;--code:#f4f4f5;--acc:#0b6bcb}
@media (prefers-color-scheme:dark){:root{--fg:#e7e7ea;--bg:#121214;--mut:#9d9da5;--rule:#2b2b30;--code:#1c1c20;--acc:#6aa8ff}}
*{box-sizing:border-box}body{margin:0;font:16px/1.6 system-ui,-apple-system,"Segoe UI",sans-serif;color:var(--fg);background:var(--bg)}
nav{border-bottom:1px solid var(--rule);padding:.75rem 1.5rem;display:flex;gap:1.25rem;flex-wrap:wrap;font-size:.92rem}
nav b{margin-right:.5rem}nav a{color:var(--mut);text-decoration:none}nav a[aria-current]{color:var(--fg);font-weight:600}
main{max-width:980px;margin:0 auto;padding:1.5rem}a{color:var(--acc)}
table{border-collapse:collapse;margin:1rem 0;font-size:.9rem;display:block;overflow-x:auto}
th,td{border-bottom:1px solid var(--rule);padding:.35rem .7rem;text-align:left;font-variant-numeric:tabular-nums}
code,pre{font:13.5px/1.5 ui-monospace,"SF Mono",Consolas,monospace;background:var(--code);border-radius:4px}
code{padding:.1rem .3rem}pre{padding:.9rem 1rem;overflow-x:auto}pre code{padding:0;background:none}
h1,h2,h3{line-height:1.25}h2{margin-top:2.2rem;border-bottom:1px solid var(--rule);padding-bottom:.3rem}
footer{max-width:980px;margin:2rem auto;padding:0 1.5rem;color:var(--mut);font-size:.85rem}
"""

links = {"README.md": "index.html", "BENCHMARKS.md": "benchmarks.html", "LIMITATIONS.md": "limitations.html",
         "docs/DESIGN.md": "design.html", "docs/RELEASING.md": "releasing.html"}

for fname, title, src in pages:
    text = pathlib.Path(src).read_text(encoding="utf-8")
    for md, target in links.items():
        text = text.replace(f"]({md})", f"]({target})")
    body = markdown.markdown(text, extensions=["tables", "fenced_code", "toc"])
    nav = "".join(
        f'<a href="{f}"{" aria-current=page" if f == fname else ""}>{html.escape(t)}</a>' for f, t, _ in pages
    )
    page = f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{html.escape(title)} · ChronoTrace</title><style>{CSS}</style></head>
<body><nav><b>ChronoTrace</b>{nav}<a href="api/chronotrace_core/index.html">API</a></nav>
<main>{body}</main>
<footer>Numbers on CI pages come from a GitHub-hosted runner for this release; see Benchmarks for how to reproduce them.
Raw data: <a href="bench.json">bench.json</a> · <a href="criterion.json">criterion.json</a></footer></body></html>"""
    (out / fname).write_text(page, encoding="utf-8")
print(f"wrote {len(pages)} pages to {out}/")
