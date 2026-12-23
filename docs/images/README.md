# README pictures

The pictures are drawn from the files in `tests/samples`, read in memory and never changed.
[render](render) is a small crate of its own that reads the samples with this library and draws
them as SVG with the viewer's `ecad-svg`. [render.mjs](render.mjs) crops the drawings, adds the
captions and saves PNG files at twice the shown size.

| Picture | Source | Shows |
| --- | --- | --- |
| `board.png` | `simple.PcbDoc` | The whole board |
| `sheet.png` | `simple.SchDoc` | The sheet without its title block |
| `symbols.png` | `simple.SchLib` | Three of its symbols |
| `footprint.png` | `Simple.PcbLib` | One footprint as read, and written and read again |

To make them again, from the repository root, with
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) checked out next to it
and Playwright with Chromium installed (`npm install -g playwright`, then
`npx playwright install chromium`):

```sh
python3 - <<'PY'
import subprocess, sys, tempfile
with tempfile.TemporaryDirectory(prefix="altium-svg-") as svg:
    subprocess.run([sys.executable, "../../../scripts/clean-build.py", "run", "--locked", "--", svg],
                   cwd="docs/images/render", check=True)
    subprocess.run(["node", "docs/images/render.mjs", svg], check=True)
PY
```

Look at every picture before committing it. The origin and license of the samples are in
[THIRD-PARTY.md](../../THIRD-PARTY.md).
