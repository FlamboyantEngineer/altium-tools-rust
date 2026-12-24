# Build instructions

- Use Python 3.11+ and Rust 1.95+ with `../pcb-viewer-rust` beside this checkout.
  See [README.md](README.md). Use `python3` on Linux and WSL.
- Check `python ../pcb-dev.py --help` for v2 and the `altium` alias. For ordinary
  development use `python ../pcb-dev.py altium check ::: test --features edit`.
  Keep related stages together. Only PCB Copilot maintains the launcher and
  `../.pcb-cache`. Never run `cargo clean` against shared outputs.
- For CI, a release gate or explicit fallback when the launcher is absent, use
  `python scripts/clean-build.py`. It passes `WORKSPACE` to the sibling viewer
  runner with `runpy` and cleans this checkout's private `target` once per call.
  Use `--preview` before the first stage to inspect the plan. Never fall back
  after a failed safety check. Direct Cargo is for formatting and inspection only.
- Run `python scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked`
  for cold parser verification under one lock.
- Wait for conflicting builds to finish. Investigate unknown files, locked
  outputs and redirects before retrying. Never bypass a failed cleanup or
  clean a sibling target. Keep verification reports outside `target`.
- Follow the [code quality rules](https://github.com/FlamboyantEngineer/pcb-viewer-rust/blob/dev/docs/code-quality.md): finished work, comments that give reasons, no hidden
  failures, no copied blocks. Run `python3 scripts/check-slop.py` before every commit; CI runs it too.
- A behaviour change updates its spec ([specs/](specs/README.md)) in the same pull request.
- Keep Altium documents, libraries, examples, expected hashes and `tests/samples` read-only. Run sample comparisons in memory. Discard generated comparison data even when parsing or comparison fails.

The runner hashes original samples around tests. Use `tests/fixture` for file edits. Preserve historical `sample-readonly` and `verify-devmerge-diff` evidence.
Keep the fixture lease open until the comparison finishes. An unexpected
owner, link or backup name is a reason to inspect the job before retrying.

## Local storage

Local launcher v2.2 runs incremental dev and test builds without debugging symbols.
Use `python ../pcb-dev.py altium --full-debug test` for breakpoints.
Inspect `python ../pcb-dev.py storage` or `python ../pcb-dev.py doctor` for cache
pressure. Keep the managed lease through all consumers. Use the normal launcher
for linked checkouts. Reserve private cold builds for explicit verification or CI.
