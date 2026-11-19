# Oracle capture tooling

Untested tooling for recording reference traces from NeeView 46.3 on Windows.
The procedure, trace format and trace matrix are in
[docs/oracle/README.md](../docs/oracle/README.md).

- `capture/`: host script, driver and observer scripts, common setup, seed profile.
- `cases/`: one authored case file per trace ID.
- `traces/<trace-id>/trace.json`: captured traces; a ledger test ID `replay:<trace-id>`
  resolves here. None exist yet.
