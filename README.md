# Leafturn

A cross-platform (Linux Wayland/X11, macOS, Windows) image, comic and book viewer that
aims for workflow parity with [NeeView](https://github.com/neelabo/NeeView) 46.3, written in Rust
on [GPUI Kit](https://github.com/longbridge/gpui-kit). "Leafturn" is a working name.

The [first reader build](docs/kill-test/README.md) opens CBZ and CBR comics on Linux.

- [PLAN.md](PLAN.md): the master plan (architecture, rendering, plugins, UX and theming, import,
  packaging, performance budgets, roadmap, risks).
- [docs/council/](docs/council/): the nine independent plans the master plan was merged from, the
  shared brief, and [JUDGMENT.md](docs/council/JUDGMENT.md) with the scorecard and what was taken
  from each.
- `scripts/fetch-neeview-ref.sh` checks out the NeeView source at the reference commit into
  `ref/NeeView` (git-ignored). The council plans cite paths in that tree.

Leafturn is an independent project, compatible with and inspired by NeeView. It is not affiliated
with or endorsed by NeeView's author.

## Setup

Install rustup, uv and Bash (Git Bash works on Windows). On Linux, the workspace build also
requires the libarchive development package (`libarchive-dev` on Debian and Ubuntu) for the
separate archive worker. Run these commands from the repository root.

```sh
rustup component add llvm-tools-preview
cargo install --locked cargo-nextest --version 0.9.151
cargo install --locked cargo-llvm-cov --version 0.9.1
cargo install --locked cargo-deny --version 0.21.0
uv sync --locked --group dev
uv run --locked pre-commit install --install-hooks -t pre-commit
hook=$(git rev-parse --git-path hooks/pre-push)
install -m 755 tools/pre_push.sh "$hook"
cargo build --locked --workspace
cargo nextest run --locked --workspace
```

The generic gate hooks come from forge (`poipoi300/forge`, private) at the
commit `.pre-commit-config.yaml` pins; pre-commit clones it with your git
credentials. The pre-push hook is a self-contained copy, so rerun the `install`
line after `tools/pre_push.sh` changes. The workspace pins Rust 1.100.0. See [AGENTS.md](AGENTS.md) for gate commands,
[the parity ledger](ledger/README.md) for row ownership and verification, and
[the spike report template](docs/spikes/README.md) for Phase 0 measurements.

CI runs forge's gate workflow, which clones private forge with a token from the
repository secret `FORGE_TOKEN`. Create a fine-grained personal access token
whose repository access is only `poipoi300/forge`, with the Contents permission
set to read-only and nothing else, then add it under this repository's
Settings → Secrets and variables → Actions as `FORGE_TOKEN`. Without it every
gate lane fails while cloning forge.
