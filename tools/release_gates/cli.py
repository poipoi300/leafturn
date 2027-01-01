"""Command line for the release gates."""

import argparse
import json
import os
import sys
from pathlib import Path

from tools.release_gates import GateError
from tools.release_gates.canary import (
    apply_canary,
    canary_matrix,
    cargo_metadata,
    compatibility_summary,
    packages_from_lock,
    packages_from_metadata,
    parse_spec,
    resolution_from_metadata_file,
    restore_canary,
    verify_resolution,
)
from tools.release_gates.channels import plan, plan_all
from tools.release_gates.install import run_rust_seed, run_rust_upgrade, verify_portable
from tools.release_gates.library_upgrade import catalog_sql, seed_v1, upgrade_v1
from tools.release_gates.soak import (
    SYNTHETIC,
    derive_metrics,
    failed,
    format_table,
    judge,
    load_jsonl,
    reader_samples_from_probe,
    require_checkpoint_interval,
    run_soak,
    sample_host,
    write_snapshot,
)

DEFAULT_BUDGETS = {
    "first_preview_ms": 5_000.0,
    "warm_spread_turn_p95_ms": 1_000.0,
    "rss_ceiling_bytes": float(4 * 1024**3),
    "idle_wakeup_hz": 10_000.0,
    # Hourly slope extrapolated from a short trace. Sized so a 20s CI soak can
    # jitter without failing, and a multi-hundred-megabyte climb still misses.
    "memory_growth_bytes_per_hour": float(64 * 1024**3),
}


def _steps(steps: object) -> object:
    payload = []
    for step in steps:
        item = {"name": step.name, "summary": step.summary, "commands": list(step.commands)}
        if step.alternate:
            item["alternate"] = list(step.alternate)
        payload.append(item)
    return payload


def _mapping(path: Path) -> dict[str, float | None]:
    payload = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(payload, dict):
        raise GateError(f"{path} must be a JSON object")
    return payload


def _code(value: str) -> int:
    try:
        return int(value)
    except ValueError as error:
        raise GateError(f"exit code must be an integer: {value}") from error


def _plan(args: argparse.Namespace) -> int:
    if args.all:
        payload = {channel: _steps(steps) for channel, steps in plan_all().items()}
    else:
        if not args.channel:
            raise GateError("plan needs --channel or --all")
        payload = {args.channel: _steps(plan(args.channel))}
    print(json.dumps(payload, indent=2))
    return 0


def _verify(args: argparse.Namespace) -> int:
    root = Path(args.root)
    sql = catalog_sql(root)
    binary = Path(args.binary)

    def prepare(library: Path, book: Path) -> None:
        if args.upgrader == "rust" or os.name == "nt":
            run_rust_seed(library, book, root=root)
            return
        seed_v1(library, book, sql)

    def upgrade(library: Path, book: Path) -> dict[str, object]:
        if args.upgrader == "python":
            return upgrade_v1(library, sql)
        return run_rust_upgrade(library, book, root=root)

    offline = None if args.offline == "auto" else args.offline
    report = verify_portable(
        binary=binary,
        prefix=Path(args.prefix),
        work=Path(args.work),
        prepare=prepare,
        upgrader=upgrade,
        offline_mode=offline,
        check_probe=args.check_probe,
    )
    print(json.dumps(report, indent=2, default=str))
    return 0


def _write_trace(trace: Path, samples: list[dict[str, object]]) -> None:
    trace.parent.mkdir(parents=True, exist_ok=True)
    trace.write_text("".join(json.dumps(sample) + "\n" for sample in samples), encoding="utf-8")
    write_snapshot(trace, trace.with_name(trace.name + ".checkpoint"), True)


def _soak(args: argparse.Namespace) -> int:
    interval = require_checkpoint_interval(float(args.checkpoint_interval_secs))
    trace = Path(args.trace)
    if args.probe_jsonl:
        samples = reader_samples_from_probe(load_jsonl(Path(args.probe_jsonl)))
        _write_trace(trace, samples)
        kind = "reader-probe"
    else:
        launch = float(args.harness_launch_ms)

        def sample() -> dict[str, object]:
            return sample_host(launch)

        samples = run_soak(
            trace=trace,
            duration=float(args.duration_secs),
            checkpoint_interval=interval,
            sample_interval=float(args.sample_interval_secs),
            sample=sample,
        )
        kind = SYNTHETIC
    print(json.dumps({"samples": len(samples), "trace": args.trace, "probe_kind": kind}))
    return 0


def _bench(args: argparse.Namespace) -> int:
    if args.baseline is None and not args.allow_self_baseline:
        raise GateError("bench-gate needs --baseline or --allow-self-baseline")
    actual = derive_metrics(load_jsonl(Path(args.trace)))
    kind = str(actual.get("probe_kind"))
    if kind == SYNTHETIC and not args.allow_synthetic:
        raise GateError("synthetic harness trace is not a reader probe; pass --allow-synthetic")
    budgets = DEFAULT_BUDGETS if args.budgets is None else _mapping(Path(args.budgets))
    baseline = actual if args.baseline is None else _mapping(Path(args.baseline))
    rows = judge(actual, baseline, budgets, threshold=float(args.threshold))
    table = format_table(rows)
    sys.stdout.write(table)
    allow_unavailable = bool(args.allow_synthetic and kind == SYNTHETIC)
    did_fail = failed(rows, allow_unavailable=allow_unavailable)
    if args.json_out:
        Path(args.json_out).write_text(
            json.dumps(
                {
                    "failed": did_fail,
                    "probe_kind": kind,
                    "metrics": {key: value for key, value in actual.items()},
                    "table": table,
                    "rows": [
                        row.__dict__ | {"delta": None if row.delta is None else float(row.delta)}
                        for row in rows
                    ],
                },
                indent=2,
            ),
            encoding="utf-8",
        )
    return 1 if did_fail else 0


def _canary_matrix(_args: argparse.Namespace) -> int:
    payload = canary_matrix(os.environ.get("EVENT_NAME", ""), os.environ.get("INCLUDE_FAST", ""))
    print(json.dumps(payload, separators=(",", ":")))
    return 0


def _canary_apply(args: argparse.Namespace) -> int:
    spec = parse_spec(args.kit_ref, args.fast, args.fast_ref)
    apply_canary(Path(args.workspace), spec, Path(args.state))
    print(json.dumps({"applied": True, "fast": spec.fast, "kit_ref": spec.kit_ref}))
    return 0


def _canary_restore(args: argparse.Namespace) -> int:
    restored = restore_canary(Path(args.state))
    print(json.dumps({"restored": restored}))
    return 0


def _canary_verify(args: argparse.Namespace) -> int:
    spec = parse_spec(args.kit_ref, args.fast, args.fast_ref)
    if args.metadata:
        selected = resolution_from_metadata_file(Path(args.metadata), spec)
    elif args.lock:
        selected = verify_resolution(packages_from_lock(Path(args.lock).read_text(encoding="utf-8")), spec)
    else:
        selected = verify_resolution(packages_from_metadata(cargo_metadata(Path(args.workspace))), spec)
    print(json.dumps({"resolved": True, "selected": selected}))
    return 0


def _canary_summary(args: argparse.Namespace) -> int:
    spec = parse_spec(args.kit_ref, args.fast, args.fast_ref)
    summary = compatibility_summary(
        spec,
        check_exit=_code(args.check_exit),
        smoke_exit=_code(args.smoke_exit),
        restored=args.restored == "true",
        resolved=args.resolved == "true",
    )
    text = json.dumps(summary, indent=2)
    if args.output:
        Path(args.output).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0 if summary["compatible"] else 1


def build_parser() -> argparse.ArgumentParser:
    """The release-gate argument parser."""

    parser = argparse.ArgumentParser(prog="release-gates")
    commands = parser.add_subparsers(dest="command", required=True)

    plan_cmd = commands.add_parser("plan")
    plan_cmd.add_argument("--channel")
    plan_cmd.add_argument("--all", action="store_true")
    plan_cmd.set_defaults(func=_plan)

    verify = commands.add_parser("verify-portable")
    verify.add_argument("--binary", required=True)
    verify.add_argument("--prefix", required=True)
    verify.add_argument("--work", required=True)
    verify.add_argument("--root", default=".")
    verify.add_argument("--upgrader", choices=("python", "rust"), default="rust")
    verify.add_argument("--offline", choices=("auto", "proxy", "netns"), default="auto")
    verify.add_argument("--check-probe", action="store_true")
    verify.set_defaults(func=_verify)
    legacy = commands.add_parser("verify-linux")
    legacy.add_argument("--binary", required=True)
    legacy.add_argument("--prefix", required=True)
    legacy.add_argument("--work", required=True)
    legacy.add_argument("--root", default=".")
    legacy.add_argument("--upgrader", choices=("python", "rust"), default="rust")
    legacy.add_argument("--offline", choices=("auto", "proxy", "netns"), default="auto")
    legacy.add_argument("--check-probe", action="store_true")
    legacy.set_defaults(func=_verify)

    soak = commands.add_parser("soak")
    soak.add_argument("--trace", required=True)
    soak.add_argument("--duration-secs", default="0")
    soak.add_argument("--checkpoint-interval-secs", default="120")
    soak.add_argument("--sample-interval-secs", default="1")
    soak.add_argument("--harness-launch-ms", default="0")
    soak.add_argument("--probe-jsonl")
    soak.set_defaults(func=_soak)

    bench = commands.add_parser("bench-gate")
    bench.add_argument("--trace", required=True)
    bench.add_argument("--baseline")
    bench.add_argument("--budgets")
    bench.add_argument("--threshold", default="0.10")
    bench.add_argument("--json-out")
    bench.add_argument("--allow-self-baseline", action="store_true")
    bench.add_argument("--allow-synthetic", action="store_true")
    bench.set_defaults(func=_bench)

    matrix = commands.add_parser("canary-matrix")
    matrix.set_defaults(func=_canary_matrix)

    apply = commands.add_parser("canary-apply")
    apply.add_argument("--workspace", required=True)
    apply.add_argument("--state", required=True)
    apply.add_argument("--kit-ref", default="main")
    apply.add_argument("--fast", choices=("true", "false"), default="false")
    apply.add_argument("--fast-ref", default="main")
    apply.set_defaults(func=_canary_apply)

    restore = commands.add_parser("canary-restore")
    restore.add_argument("--state", required=True)
    restore.set_defaults(func=_canary_restore)

    verify_canary = commands.add_parser("canary-verify")
    verify_canary.add_argument("--workspace", default=".")
    verify_canary.add_argument("--metadata")
    verify_canary.add_argument("--lock")
    verify_canary.add_argument("--kit-ref", default="main")
    verify_canary.add_argument("--fast", choices=("true", "false"), default="false")
    verify_canary.add_argument("--fast-ref", default="main")
    verify_canary.set_defaults(func=_canary_verify)

    summary = commands.add_parser("canary-summary")
    summary.add_argument("--kit-ref", default="main")
    summary.add_argument("--fast", choices=("true", "false"), default="false")
    summary.add_argument("--fast-ref", default="main")
    summary.add_argument("--check-exit", required=True)
    summary.add_argument("--smoke-exit", required=True)
    summary.add_argument("--restored", choices=("true", "false"), required=True)
    summary.add_argument("--resolved", choices=("true", "false"), required=True)
    summary.add_argument("--output")
    summary.set_defaults(func=_canary_summary)
    return parser


def main(argv: list[str] | None = None) -> int:
    """Run one release-gate command. Returns a process status."""

    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exited:
        return int(exited.code) if exited.code is not None else 2
    try:
        return int(args.func(args))
    except GateError as error:
        print(error, file=sys.stderr)
        return 1


__all__ = ["DEFAULT_BUDGETS", "main"]
