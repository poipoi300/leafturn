# Leafturn

A planned cross-platform (Linux Wayland/X11, macOS, Windows) image, comic and book viewer that
aims for workflow parity with [NeeView](https://github.com/neelabo/NeeView) 46.3, written in Rust
on [GPUI Kit](https://github.com/longbridge/gpui-kit). "Leafturn" is a working name.

**Status: planning only. Nothing is built yet.**

- [PLAN.md](PLAN.md): the master plan (architecture, rendering, plugins, UX and theming, import,
  packaging, performance budgets, roadmap, risks).
- [docs/council/](docs/council/): the nine independent plans the master plan was merged from, the
  shared brief, and [JUDGMENT.md](docs/council/JUDGMENT.md) with the scorecard and what was taken
  from each.
- `scripts/fetch-neeview-ref.sh` checks out the NeeView source at the reference commit into
  `ref/NeeView` (git-ignored). The council plans cite paths in that tree.

Leafturn is an independent project, compatible with and inspired by NeeView. It is not affiliated
with or endorsed by NeeView's author.
