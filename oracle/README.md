# Oracle capture tooling

Tooling for recording reference traces from NeeView 46.3 on Windows.
The procedure, trace format and trace matrix are in
[docs/oracle/README.md](../docs/oracle/README.md).

- `capture/`: host script (`Invoke-OracleRun.ps1`), driver and observer scripts, common setup, seed profile.
- `cases/`: authored case files covering all 25 Issue #19 traces, 6 paired restart seed sessions (`*-seed.json`), and `smoke-open-even.json`.
- `tests/`: offline PowerShell tests exercising `Invoke-OracleRun.ps1` with simulated inputs.
- `samples/`: synthetic inputs and observations for the Rust harness tests.
- `traces/<trace-id>/trace.json`: real captured Windows traces; a ledger test ID `replay:<trace-id>`
  resolves here. None exist yet (`cargo run --locked -p xtask -- oracle-check` reports 0/25 captured).
