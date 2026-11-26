"""Release-gate plans, catalog upgrade, canary restore, and soak regression."""

import builtins
import json
import os
import stat
import subprocess
import sys
import types
import zipfile
from pathlib import Path

import pytest

from tools.release_gates import GateError
from tools.release_gates.canary import (
    FAST_PACKAGES,
    KIT_GIT,
    apply_canary,
    compatibility_summary,
    manifests,
    parse_spec,
    relax_kit_pin,
    require_ref,
    restore_canary,
)
from tools.release_gates.channels import STEP_NAMES, channel_ids, plan, plan_all
from tools.release_gates.cli import DEFAULT_BUDGETS, main
from tools.release_gates.install import (
    CommandResult,
    _cargo_runner,
    apply_offline,
    assert_offline,
    extract_portable_zip,
    isolated_env,
    netns_available,
    require_desktop,
    run_command,
    run_rust_upgrade,
    rust_upgrade_command,
    select_offline_mode,
    unexpected_leftovers,
    uninstall_prefix,
    verify_portable,
    write_desktop,
)
from tools.release_gates.library_upgrade import (
    APPLICATION_ID,
    BOOKMARK_AT,
    HISTORY_ACCESS,
    catalog_sql,
    read_membership,
    seed_v1,
    upgrade_v1,
)
from tools.release_gates.soak import (
    METRICS,
    counters_from,
    derive_metrics,
    failed,
    format_table,
    growth_per_hour,
    host_counters,
    judge,
    load_jsonl,
    percentile_nearest,
    portable_counters,
    require_checkpoint_interval,
    require_sample_interval,
    resident_bytes,
    run_soak,
    sample_host,
    voluntary_switches,
    wakeup_rate,
    write_snapshot,
)

ROOT = Path(__file__).resolve().parents[1]
SQL = catalog_sql(ROOT)
PINS = (
    "d23441a48e516b6c34aea4fa41551a30e30af803",
    "d1527c8f67ef9af357290475d4af4b0fab8f12e0",
    "cf430e030ddbb5b0abf93d22962f4752f3646cd9",
)


def _script(path: Path, body: str) -> None:
    path.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def _row(**overrides: object) -> dict[str, object]:
    sample = {
        "t_s": 0.0,
        "first_preview_ms": 10.0,
        "spread_turn_ms": 4.0,
        "rss_bytes": 1000,
        "idle_wakeups": 1,
        "idle": True,
    }
    sample.update(overrides)
    return sample


def _trace(path: Path, rows: list[dict[str, object]]) -> None:
    path.write_text("".join(json.dumps(row) + "\n" for row in rows) + "\n", encoding="utf-8")


def _numbers(value: float) -> dict[str, float]:
    return dict.fromkeys(METRICS, value)


def test_every_channel_plans_the_five_release_steps():
    assert channel_ids() == (
        "linux-flatpak",
        "linux-appimage",
        "macos-dmg",
        "windows-msi-msix",
        "windows-portable-zip",
    )
    planned = plan_all()
    assert set(planned) == set(channel_ids())
    for channel_id, steps in planned.items():
        assert tuple(step.name for step in steps) == STEP_NAMES
        assert all(step.commands for step in steps)
        assert "SQLite" in steps[3].summary
    flatpak = plan("linux-flatpak")
    assert "MimeType" in flatpak[1].summary
    assert "--unshare=network" in flatpak[2].commands
    assert "Launch Services" in plan("macos-dmg")[1].summary
    assert "ProgID" in plan("windows-msi-msix")[1].summary
    with pytest.raises(GateError, match="unknown channel other"):
        plan("other")


def test_version_one_library_keeps_history_and_gains_a_bookmark(tmp_path: Path):
    library = tmp_path / "nested" / "library.sqlite"
    book = tmp_path / "book.cbz"
    book.write_bytes(b"cbz")
    seed_v1(library, book, SQL)
    before = read_membership(library)
    assert before["schema"] == 1
    assert before["application_id"] == APPLICATION_ID
    assert before["history"] == [(1, HISTORY_ACCESS)]
    assert before["bookmarks"] == []
    assert json.loads(
        __import__("sqlite3").connect(library).execute("SELECT mapped_path FROM book").fetchone()[0]
    ) == os.fspath(book)

    upgraded = upgrade_v1(library, SQL)
    assert upgraded["preserved"] is True
    assert upgraded["schema"] == 2
    assert upgraded["history"] == [(1, HISTORY_ACCESS)]
    assert upgraded["bookmarks"] == [(1, BOOKMARK_AT)]
    with pytest.raises(GateError, match="user_version 1"):
        upgrade_v1(library, SQL)


def test_seed_and_upgrade_reject_a_library_with_nothing_to_carry(tmp_path: Path):
    library = tmp_path / "library.sqlite"
    with pytest.raises(GateError, match="absolute"):
        seed_v1(library, Path("book.cbz"), SQL)
    book = tmp_path / "book.cbz"
    book.write_bytes(b"cbz")
    seed_v1(library, book, SQL)
    connection = __import__("sqlite3").connect(library)
    connection.execute("DELETE FROM history")
    connection.commit()
    connection.close()
    with pytest.raises(GateError, match="no history"):
        upgrade_v1(library, SQL)


def test_sql_upgrade_fails_when_history_does_not_survive(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    library = tmp_path / "library.sqlite"
    book = tmp_path / "book.cbz"
    book.write_bytes(b"cbz")
    seed_v1(library, book, SQL)
    real = read_membership

    def hide_history(path: Path) -> dict[str, object]:
        found = real(path)
        if found["schema"] == 2:
            return {**found, "history": []}
        return found

    monkeypatch.setattr("tools.release_gates.library_upgrade.read_membership", hide_history)
    with pytest.raises(GateError, match="changed membership"):
        upgrade_v1(library, SQL)


def test_portable_install_upgrades_offline_and_leaves_nothing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    binary = tmp_path / "lt-app"
    out = tmp_path / "child-env.json"
    _script(
        binary,
        "import json, os, sys\n"
        f"from pathlib import Path\n"
        f"Path({str(out)!r}).write_text(json.dumps(dict(os.environ)))\n"
        "raise SystemExit(0)\n",
    )
    monkeypatch.setenv("WAYLAND_DISPLAY", "wayland-user")
    monkeypatch.setenv("DISPLAY", ":9")
    prefix = tmp_path / "prefix"
    work = tmp_path / "work"
    code, stdout, stderr = _capture(
        main,
        [
            "verify-linux",
            "--binary",
            str(binary),
            "--prefix",
            str(prefix),
            "--work",
            str(work),
            "--root",
            str(ROOT),
            "--upgrader",
            "python",
            "--offline",
            "proxy",
        ],
    )
    assert code == 0, stderr
    report = json.loads(stdout)
    assert report["help_code"] == 0
    assert report["offline"] == "proxy"
    assert report["upgrade"]["preserved"] is True
    assert report["upgrade"]["bookmarks"] == [[1, BOOKMARK_AT]]
    assert report["leftovers"] == []
    assert not prefix.exists()
    child = json.loads(out.read_text(encoding="utf-8"))
    assert child["http_proxy"] == "http://127.0.0.1:9"
    assert child["HTTPS_PROXY"] == "http://127.0.0.1:9"
    assert "WAYLAND_DISPLAY" not in child
    assert "DISPLAY" not in child
    assert "PULSE_SERVER" not in child
    assert child["HOME"] == str(work / "home")
    assert child["PIPEWIRE_REMOTE"].endswith("no-pipewire")
    runtime = Path(child["XDG_RUNTIME_DIR"])
    assert runtime == work / "runtime"
    assert stat.S_IMODE(runtime.stat().st_mode) == 0o700


def test_failed_open_and_a_rewritten_library_still_remove_the_prefix(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    binary = tmp_path / "lt-app"
    _script(binary, "raise SystemExit(1)\n")
    prefix = tmp_path / "prefix"
    code, _stdout, stderr = _capture(
        main,
        [
            "verify-linux",
            "--binary",
            str(binary),
            "--prefix",
            str(prefix),
            "--work",
            str(tmp_path / "work"),
            "--root",
            str(ROOT),
            "--upgrader",
            "python",
            "--offline",
            "proxy",
        ],
    )
    assert code == 1
    assert "offline open failed" in stderr
    assert not prefix.exists()

    _script(binary, "raise SystemExit(0)\n")
    real_extract = extract_portable_zip
    calls = {"n": 0}

    def clobber(archive: Path, destination: Path) -> Path:
        calls["n"] += 1
        staged = real_extract(archive, destination)
        if calls["n"] == 2:
            (destination / "library.sqlite").write_bytes(b"clobber")
        return staged

    monkeypatch.setattr("tools.release_gates.install.extract_portable_zip", clobber)
    with pytest.raises(GateError, match="rewrote library.sqlite"):
        verify_portable(
            binary=binary,
            prefix=prefix,
            work=tmp_path / "rewrite",
            prepare=lambda library, book: seed_v1(library, book, SQL),
            upgrader=lambda library, book: upgrade_v1(library, SQL),
            offline_mode="proxy",
        )
    assert not prefix.exists()


def test_upgrade_rejection_and_archive_edges(tmp_path: Path):
    binary = tmp_path / "lt-app"
    _script(binary, "raise SystemExit(0)\n")
    prefix = tmp_path / "prefix"
    with pytest.raises(GateError, match="did not preserve"):
        verify_portable(
            binary=binary,
            prefix=prefix,
            work=tmp_path / "work",
            prepare=lambda library, _book: library.write_bytes(b"v1"),
            upgrader=lambda _library, _book: {"preserved": False},
            offline_mode="proxy",
        )
    assert not prefix.exists()

    hostile = tmp_path / "hostile.zip"
    with zipfile.ZipFile(hostile, "w") as archive:
        archive.writestr("../evil", b"x")
    with pytest.raises(GateError, match="escapes"):
        extract_portable_zip(hostile, tmp_path / "out")
    absolute = tmp_path / "absolute.zip"
    with zipfile.ZipFile(absolute, "w") as archive:
        archive.writestr("/tmp/evil", b"x")
    with pytest.raises(GateError, match="escapes"):
        extract_portable_zip(absolute, tmp_path / "out2")
    empty = tmp_path / "empty.zip"
    with zipfile.ZipFile(empty, "w") as archive:
        archive.writestr("readme.txt", b"x")
    with pytest.raises(GateError, match="did not contain lt-app"):
        extract_portable_zip(empty, tmp_path / "out3")


def test_auto_offline_uses_the_selected_mode(tmp_path: Path):
    binary = tmp_path / "lt-app"
    _script(binary, "raise SystemExit(0)\n")

    def runner(argv: list[str], env: dict[str, str]) -> CommandResult:
        if "1.1.1.1" in " ".join(argv):
            return CommandResult(1, "", "refused")
        assert env.get("http_proxy") in (None, "http://127.0.0.1:9")
        return CommandResult(0, "", "")

    report = verify_portable(
        binary=binary,
        prefix=tmp_path / "prefix",
        work=tmp_path / "work",
        prepare=lambda library, _book: library.write_bytes(b"v1"),
        upgrader=lambda _library, _book: {"preserved": True},
        runner=runner,
    )
    assert report["offline"] in {"netns", "proxy"}
    assert report["help_code"] == 0
    assert not (tmp_path / "prefix").exists()


def test_desktop_offline_and_uninstall_checks(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    binary = tmp_path / "lt-app"
    binary.write_bytes(b"bin")
    desktop = tmp_path / "share" / "leafturn.desktop"
    write_desktop(desktop, binary)
    require_desktop(desktop, binary)
    desktop.write_text("[Desktop Entry]\nExec=/bin/other\nMimeType=application/zip;\n", encoding="utf-8")
    with pytest.raises(GateError, match="does not activate"):
        require_desktop(desktop, binary)
    desktop.write_text("[Desktop Entry]\nType=Application\nExec=" + str(binary) + "\nMimeType=;\n", encoding="utf-8")
    with pytest.raises(GateError, match="does not activate"):
        require_desktop(desktop, binary)

    argv, env = apply_offline("proxy", ["leafturn", "--help"], {"PATH": "/usr/bin"})
    assert argv == ["leafturn", "--help"]
    assert env["ALL_PROXY"] == "http://127.0.0.1:9"
    assert_offline("proxy", env, lambda _argv, _env: CommandResult(0, "", ""))
    broken = dict(env)
    broken.pop("http_proxy")
    with pytest.raises(GateError, match="http_proxy"):
        assert_offline("proxy", broken, lambda _argv, _env: CommandResult(0, "", ""))
    wrapped, _env = apply_offline("netns", ["leafturn"], {})
    assert wrapped[:4] == ["unshare", "--net", "--map-root-user", "--"]
    with pytest.raises(GateError, match="unknown offline mode"):
        apply_offline("wire", ["leafturn"], {})
    with pytest.raises(GateError, match="unknown offline mode"):
        assert_offline("wire", {}, lambda _argv, _env: CommandResult(0, "", ""))
    with pytest.raises(GateError, match="1.1.1.1"):
        assert_offline("netns", {}, lambda _argv, _env: CommandResult(0, "", ""))
    assert_offline("netns", {}, lambda _argv, _env: CommandResult(1, "", "refused"))

    def completed(code: int):
        def run(*_args, **_kwargs):
            return subprocess.CompletedProcess(["unshare"], code)

        return run

    assert netns_available(completed(0)) is True
    assert netns_available(completed(1)) is False

    def explode(*_args, **_kwargs):
        raise OSError("missing")

    def expire(*_args, **_kwargs):
        raise subprocess.TimeoutExpired(cmd="unshare", timeout=5)

    assert netns_available(explode) is False
    assert netns_available(expire) is False
    assert select_offline_mode(lambda: True) == "netns"
    assert select_offline_mode(lambda: False) == "proxy"
    assert select_offline_mode() in {"netns", "proxy"}
    assert run_command([sys.executable, "-c", "raise SystemExit(0)"], {}).returncode == 0

    home = tmp_path / "home"
    runtime = tmp_path / "runtime"
    isolated = isolated_env(home, runtime, {"WAYLAND_DISPLAY": "wayland-1", "NIRI_SOCKET": "sock"})
    assert "WAYLAND_DISPLAY" not in isolated
    assert "NIRI_SOCKET" not in isolated
    assert isolated["HOME"] == str(home)
    assert stat.S_IMODE(runtime.stat().st_mode) == 0o700

    prefix = tmp_path / "gone"
    assert uninstall_prefix(prefix) == []
    prefix.mkdir()
    (prefix / "lt-app").write_bytes(b"x")
    (prefix / "alias").symlink_to(prefix / "lt-app")
    assert any(path.name == "alias" for path in unexpected_leftovers(prefix))
    monkeypatch.setattr("tools.release_gates.install.shutil.rmtree", lambda *_args, **_kwargs: None)
    with pytest.raises(GateError, match="uninstall left"):
        uninstall_prefix(prefix)
    assert prefix.exists()


def test_rust_upgrade_report_is_parsed_and_rejected():
    command = rust_upgrade_command(Path("/library.sqlite"), Path("/book.cbz"))
    assert command[command.index("--"):] == [
        "--",
        "gates",
        "upgrade",
        "--library",
        "/library.sqlite",
        "--book",
        "/book.cbz",
    ]

    def accept(_argv: list[str]) -> CommandResult:
        return CommandResult(0, json.dumps({"preserved": True}), "")

    assert run_rust_upgrade(Path("library"), Path("book"), accept)["preserved"] is True

    def refuse(result: CommandResult):
        def run(_argv: list[str]) -> CommandResult:
            return result

        return run

    with pytest.raises(GateError, match="boom"):
        run_rust_upgrade(Path("library"), Path("book"), refuse(CommandResult(1, "", "boom")))
    with pytest.raises(GateError, match="xtask gates upgrade failed"):
        run_rust_upgrade(Path("library"), Path("book"), refuse(CommandResult(2, "", "  ")))
    with pytest.raises(GateError, match="did not print JSON"):
        run_rust_upgrade(Path("library"), Path("book"), refuse(CommandResult(0, "nope", "")))
    with pytest.raises(GateError, match="did not preserve"):
        run_rust_upgrade(Path("library"), Path("book"), refuse(CommandResult(0, "{}", "")))
    with pytest.raises(GateError, match="did not preserve"):
        run_rust_upgrade(Path("library"), Path("book"), refuse(CommandResult(0, "[]", "")))


def test_cargo_runner_reads_the_xtask_process(monkeypatch: pytest.MonkeyPatch):
    def fake_run(argv, **_kwargs):
        return subprocess.CompletedProcess(argv, 0, '{"preserved": true}\n', "")

    monkeypatch.setattr("tools.release_gates.install.subprocess.run", fake_run)
    assert _cargo_runner(["cargo", "run"]) == CommandResult(0, '{"preserved": true}\n', "")
    assert run_rust_upgrade(Path("library"), Path("book"))["preserved"] is True


def test_canary_patch_restores_the_original_bytes(tmp_path: Path):
    workspace = tmp_path / "repo"
    nested = workspace / "spike"
    nested.mkdir(parents=True)
    original = 'gpui-kit = { version = "=0.10.0", features = ["profiler"] }\n'
    (workspace / "Cargo.toml").write_text("[workspace]\n" + original, encoding="utf-8")
    (nested / "Cargo.toml").write_text('gpui-kit = "=0.10.0"\n', encoding="utf-8")
    (workspace / "Cargo.lock").write_bytes(b"lock-v1")
    cargo_dir = workspace / ".cargo"
    cargo_dir.mkdir()
    (cargo_dir / "config.toml").write_text("build.jobs = 1\n", encoding="utf-8")
    (cargo_dir / "keep").write_text("keep\n", encoding="utf-8")
    target = workspace / "target"
    target.mkdir()
    (target / "Cargo.toml").write_text(original, encoding="utf-8")
    git = workspace / ".git"
    git.mkdir()
    (git / "Cargo.toml").write_text(original, encoding="utf-8")
    state = tmp_path / "state"
    spec = parse_spec("main", "true", "feature/fast")
    apply_canary(workspace, spec, state)
    patched = (workspace / "Cargo.toml").read_text(encoding="utf-8")
    assert 'version = ">=0.10.0"' in patched
    assert "[patch.crates-io]" in patched
    assert KIT_GIT in patched
    assert 'branch = "feature/fast"' in patched
    for name in FAST_PACKAGES:
        assert f"{name} = " in patched
    assert (nested / "Cargo.toml").read_text(encoding="utf-8") == 'gpui-kit = ">=0.10.0"\n'
    assert (target / "Cargo.toml").read_text(encoding="utf-8") == original
    assert "git-fetch-with-cli" in (cargo_dir / "config.toml").read_text(encoding="utf-8")
    assert [path.relative_to(workspace).as_posix() for path in manifests(workspace)] == [
        "Cargo.toml",
        "spike/Cargo.toml",
    ]
    with pytest.raises(GateError, match="already has a crates.io patch"):
        apply_canary(workspace, spec, tmp_path / "other-state")
    restored = restore_canary(state)
    assert "Cargo.toml" in restored
    assert (workspace / "Cargo.toml").read_text(encoding="utf-8") == "[workspace]\n" + original
    assert (nested / "Cargo.toml").read_text(encoding="utf-8") == 'gpui-kit = "=0.10.0"\n'
    assert (workspace / "Cargo.lock").read_bytes() == b"lock-v1"
    assert (cargo_dir / "config.toml").read_text(encoding="utf-8") == "build.jobs = 1\n"
    assert (cargo_dir / "keep").read_text(encoding="utf-8") == "keep\n"
    with pytest.raises(GateError, match="no canary state"):
        restore_canary(state)


def test_canary_refuses_bad_refs_and_a_second_state(tmp_path: Path):
    workspace = tmp_path / "repo"
    workspace.mkdir()
    manifest = workspace / "Cargo.toml"
    manifest.write_text("gpui-kit = { version = \"=0.10.0\" }\n", encoding="utf-8")
    assert require_ref("kit ref", "main") == "main"
    for value in ("a/../b", 'main"', "", "..", "-main"):
        with pytest.raises(GateError, match="not a safe git ref"):
            require_ref("kit ref", value)
    with pytest.raises(GateError, match="true or false"):
        parse_spec("main", "maybe", "main")
    assert relax_kit_pin("no pin here\n") == "no pin here\n"
    state = tmp_path / "state"
    state.mkdir()
    (state / "canary-state.json").write_text("{}", encoding="utf-8")
    with pytest.raises(GateError, match="canary state already exists"):
        apply_canary(workspace, parse_spec("main", "false", "main"), state)
    assert manifest.read_text(encoding="utf-8") == 'gpui-kit = { version = "=0.10.0" }\n'
    with pytest.raises(GateError, match="not a workspace manifest"):
        apply_canary(tmp_path / "missing", parse_spec("main", "false", "main"), tmp_path / "fresh")


def test_canary_removes_files_it_created(tmp_path: Path):
    workspace = tmp_path / "repo"
    workspace.mkdir()
    (workspace / "Cargo.toml").write_text('gpui-kit = "=0.10.0"', encoding="utf-8")
    state = tmp_path / "state"
    apply_canary(workspace, parse_spec("main", "false", "main"), state)
    (workspace / "Cargo.lock").write_text("created by cargo\n", encoding="utf-8")
    assert "gpui-fast compat shims" not in json.dumps(
        compatibility_summary(parse_spec("main", "false", "main"), check_exit=0, smoke_exit=0, restored=True)
    )
    summary = compatibility_summary(parse_spec("main", "true", "main"), check_exit=0, smoke_exit=0, restored=True)
    assert summary["compatible"] is True
    assert summary["gpui_pre"] == "gpui-fast compat shims"
    assert summary["packages"] == ["gpui-kit", *FAST_PACKAGES]
    failed_summary = compatibility_summary(
        parse_spec("main", "false", "main"), check_exit=1, smoke_exit=0, restored=False
    )
    assert failed_summary["compatible"] is False
    assert failed_summary["gpui_pre"] == "crates.io pin declared by the patched gpui-kit manifest"
    restore_canary(state)
    assert not (workspace / "Cargo.lock").exists()
    assert not (workspace / ".cargo").exists()
    assert (workspace / "Cargo.toml").read_text(encoding="utf-8") == 'gpui-kit = "=0.10.0"'


def test_checkpoint_interval_and_soak_snapshots(tmp_path: Path):
    assert require_checkpoint_interval(120) == 120
    with pytest.raises(GateError, match="checkpoint interval"):
        require_checkpoint_interval(120.1)
    with pytest.raises(GateError, match="checkpoint interval"):
        require_checkpoint_interval(0)
    assert require_sample_interval(120, 120) == 120
    with pytest.raises(GateError, match="sample interval"):
        require_sample_interval(0, 120)
    with pytest.raises(GateError, match="sample interval"):
        require_sample_interval(121, 120)

    trace = tmp_path / "soak.jsonl"
    state = {"t": 0.0}
    events: list[bool] = []

    def clock() -> float:
        return state["t"]

    def sleep(seconds: float) -> None:
        state["t"] += seconds

    def snapshot(path: Path, checkpoint: Path, final: bool) -> None:
        events.append(final)
        write_snapshot(path, checkpoint, final)

    samples = run_soak(
        trace=trace,
        duration=0.5,
        checkpoint_interval=0.4,
        sample_interval=0.2,
        sample=lambda: {"n": 1},
        clock=clock,
        sleep=sleep,
        snapshot=snapshot,
    )
    assert len(samples) == 3
    assert events == [False, True]
    assert (trace.parent / "soak.jsonl.checkpoint").read_bytes() == trace.read_bytes()
    assert not (trace.parent / "soak.jsonl.checkpoint.tmp").exists()

    state["t"] = 0.0
    short = tmp_path / "short.jsonl"
    once = run_soak(
        trace=short,
        duration=0,
        checkpoint_interval=120,
        sample_interval=1,
        sample=lambda: {"n": 1},
        clock=clock,
        sleep=sleep,
        snapshot=snapshot,
    )
    assert len(once) == 1
    assert once[0]["t_s"] == 0
    with pytest.raises(GateError, match="duration"):
        run_soak(
            trace=tmp_path / "bad.jsonl",
            duration=-1,
            checkpoint_interval=1,
            sample_interval=1,
            sample=lambda: {},
            clock=clock,
            sleep=sleep,
        )
    live = tmp_path / "live.jsonl"
    live_samples = run_soak(
        trace=live,
        duration=0.02,
        checkpoint_interval=120,
        sample_interval=0.01,
        sample=lambda: {"n": 1},
    )
    assert live_samples
    assert (tmp_path / "live.jsonl.checkpoint").read_bytes() == live.read_bytes()


def test_metrics_ignore_noise_and_flag_a_confirmed_regression():
    with pytest.raises(GateError, match="empty sample"):
        percentile_nearest([], 0.95)
    assert percentile_nearest([1, 2, 3], 0.95) == 3
    assert percentile_nearest([5], 0) == 5
    assert percentile_nearest([1, 2], 2) == 2
    assert wakeup_rate(
        [
            {"t_s": 0, "idle_wakeups": 0, "idle": True},
            {"t_s": 1, "idle_wakeups": 50, "idle": False},
            {"t_s": 4, "idle_wakeups": 10, "idle": True},
        ]
    ) == 2.5
    assert wakeup_rate(
        [
            {"t_s": 0, "idle_wakeups": 0, "idle": False},
            {"t_s": 2, "idle_wakeups": 5, "idle": True},
        ]
    ) == 2.5
    with pytest.raises(GateError, match="span is zero"):
        wakeup_rate(
            [
                {"t_s": 1, "idle_wakeups": 1, "idle": True},
                {"t_s": 1, "idle_wakeups": 2, "idle": True},
            ]
        )
    assert growth_per_hour([{"t_s": 1, "rss_bytes": 5}, {"t_s": 1, "rss_bytes": 9}]) == 0.0
    metrics = derive_metrics(
        [
            _row(t_s=0, spread_turn_ms=4, rss_bytes=1000, idle_wakeups=10),
            _row(t_s=2, spread_turn_ms=8, rss_bytes=2000, idle_wakeups=12),
        ]
    )
    assert metrics["first_preview_ms"] == 10
    assert metrics["warm_spread_turn_p95_ms"] == 8
    assert metrics["rss_ceiling_bytes"] == 2000
    assert metrics["idle_wakeup_hz"] == 1
    assert metrics["memory_growth_bytes_per_hour"] == pytest.approx(1_800_000)
    with pytest.raises(GateError, match="at least two samples"):
        derive_metrics([_row()])
    with pytest.raises(GateError, match="no first-preview"):
        derive_metrics([_row(first_preview_ms=None), _row(t_s=1, first_preview_ms=None)])
    with pytest.raises(GateError, match="warm spread"):
        derive_metrics(
            [
                _row(first_preview_ms=None, spread_turn_ms=None),
                _row(t_s=1, first_preview_ms=3, spread_turn_ms=1),
            ]
        )

    budgets = _numbers(2_000)
    assert failed(judge(_numbers(1_099), _numbers(1_000), budgets)) is False
    ten = judge(_numbers(1_100), _numbers(1_000), budgets)
    assert ten[0].result == "REGRESSION"
    assert failed(ten) is True
    assert failed(judge(_numbers(900), _numbers(1_000), budgets)) is False
    zero = judge(_numbers(1), _numbers(0), _numbers(1))
    assert zero[0].delta is None
    assert zero[0].result == "ok"
    assert "n/a" in format_table(zero)
    budget_only = judge(_numbers(2), _numbers(0), _numbers(1))
    assert budget_only[0].result == "BUDGET"
    both = judge(_numbers(110), _numbers(100), _numbers(100))
    assert both[0].result == "REGRESSION,BUDGET"
    assert format_table(both).endswith("\n")
    assert judge(_numbers(110), _numbers(100), _numbers(110))[0].result == "REGRESSION"
    with pytest.raises(GateError, match="missing metric"):
        judge({}, _numbers(1), budgets)
    with pytest.raises(GateError, match="relative threshold"):
        judge(_numbers(1), _numbers(1), budgets, threshold=0)
    with pytest.raises(GateError, match="relative threshold"):
        judge(_numbers(1), _numbers(1), budgets, threshold=1.01)
    assert judge(_numbers(2), _numbers(1), _numbers(3), threshold=1)[0].regression is True


def test_host_counters_fall_back_when_proc_is_missing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    status = "Name:\tpython\nvoluntary_ctxt_switches:\t42\n"
    assert voluntary_switches(status) == 42
    with pytest.raises(GateError, match="voluntary_ctxt_switches"):
        voluntary_switches("Name:\tpython\n")
    assert resident_bytes("7 8 9\n", 4096) == 8 * 4096
    statm = tmp_path / "statm"
    status_path = tmp_path / "status"
    statm.write_text("7 8 9\n", encoding="utf-8")
    status_path.write_text(status, encoding="utf-8")
    monkeypatch.setattr(os, "sysconf", lambda name: 4096)
    assert counters_from(statm, status_path) == (8 * 4096, 42)
    missing = counters_from(tmp_path / "absent-statm", tmp_path / "absent-status")
    assert missing[1] == 0 or missing[0] >= 0

    resource = types.SimpleNamespace(
        RUSAGE_SELF=0,
        getrusage=lambda _flag: types.SimpleNamespace(ru_maxrss=12),
    )
    monkeypatch.setitem(sys.modules, "resource", resource)
    monkeypatch.setattr(sys, "platform", "darwin")
    assert portable_counters() == (12, 0)
    monkeypatch.setattr(sys, "platform", "linux")
    assert portable_counters() == (12 * 1024, 0)
    monkeypatch.delitem(sys.modules, "resource")
    real_import = builtins.__import__

    def blocked(name, globals=None, locals=None, fromlist=(), level=0):
        if name == "resource":
            raise ImportError("absent")
        return real_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", blocked)
    assert portable_counters() == (0, 0)

    if Path("/proc/self/statm").is_file():
        rss, wakeups = host_counters()
        assert rss > 0
        assert wakeups >= 0
    sample = sample_host(12.5)
    assert sample["first_preview_ms"] == 12.5
    assert sample["idle"] is True
    assert float(sample["spread_turn_ms"]) >= 0


def test_cli_plans_soaks_and_judges(tmp_path: Path, capsys: pytest.CaptureFixture[str]):
    assert main(["--help"]) == 0
    assert main([]) == 2
    assert set(json.loads(_capture(main, ["plan", "--all"])[1])) == set(channel_ids())
    assert "linux-appimage" in _capture(main, ["plan", "--channel", "linux-appimage"])[1]
    assert main(["plan"]) == 1
    assert main(["plan", "--channel", "nope"]) == 1

    trace = tmp_path / "soak.jsonl"
    code, _stdout, _stderr = _capture(
        main,
        [
            "soak",
            "--trace",
            str(trace),
            "--duration-secs",
            "0",
            "--checkpoint-interval-secs",
            "120",
            "--sample-interval-secs",
            "1",
            "--first-preview-ms",
            "3",
        ],
    )
    assert code == 0
    assert (tmp_path / "soak.jsonl.checkpoint").is_file()
    assert load_jsonl(trace)[0]["first_preview_ms"] == 3
    blank = tmp_path / "blank.jsonl"
    blank.write_text('\n{"t_s": 1}\n\n', encoding="utf-8")
    assert load_jsonl(blank) == [{"t_s": 1}]
    assert (
        main(
            [
                "soak",
                "--trace",
                str(tmp_path / "x.jsonl"),
                "--duration-secs",
                "1",
                "--checkpoint-interval-secs",
                "121",
                "--sample-interval-secs",
                "1",
            ]
        )
        == 1
    )

    rows = [
        _row(t_s=0, spread_turn_ms=4, rss_bytes=1000, idle_wakeups=1),
        _row(t_s=1, spread_turn_ms=4, rss_bytes=1000, idle_wakeups=2),
    ]
    _trace(trace, rows)
    assert main(["bench-gate", "--trace", str(trace)]) == 0
    out = tmp_path / "bench.json"
    assert main(["bench-gate", "--trace", str(trace), "--json-out", str(out)]) == 0
    saved = json.loads(out.read_text(encoding="utf-8"))
    assert saved["failed"] is False
    assert saved["rows"][0]["delta"] == 0

    low = [
        _row(t_s=0, first_preview_ms=100, spread_turn_ms=100, rss_bytes=100, idle_wakeups=0),
        _row(t_s=1, first_preview_ms=100, spread_turn_ms=100, rss_bytes=100, idle_wakeups=100),
    ]
    _trace(tmp_path / "low.jsonl", low)
    low_metrics = tmp_path / "low-metrics.json"
    assert main(["bench-gate", "--trace", str(tmp_path / "low.jsonl"), "--json-out", str(low_metrics)]) == 0
    metrics_path = tmp_path / "baseline-metrics.json"
    metrics_path.write_text(
        json.dumps(json.loads(low_metrics.read_text(encoding="utf-8"))["metrics"]),
        encoding="utf-8",
    )
    hot = [
        _row(t_s=0, first_preview_ms=110, spread_turn_ms=110, rss_bytes=110, idle_wakeups=0),
        _row(t_s=1, first_preview_ms=110, spread_turn_ms=110, rss_bytes=210, idle_wakeups=110),
    ]
    _trace(tmp_path / "hot.jsonl", hot)
    code, stdout, _stderr = _capture(
        main,
        [
            "bench-gate",
            "--trace",
            str(tmp_path / "hot.jsonl"),
            "--baseline",
            str(metrics_path),
            "--json-out",
            str(out),
        ],
    )
    assert code == 1
    assert "REGRESSION" in stdout
    assert json.loads(out.read_text(encoding="utf-8"))["failed"] is True

    base = tmp_path / "base.json"
    huge = [
        _row(t_s=0, rss_bytes=10**15, idle_wakeups=0),
        _row(t_s=1, rss_bytes=10**15, idle_wakeups=1),
    ]
    _trace(tmp_path / "huge.jsonl", huge)
    assert main(["bench-gate", "--trace", str(tmp_path / "huge.jsonl")]) == 1
    assert main(["bench-gate", "--trace", str(trace), "--threshold", "0"]) == 1
    base.write_text("[]", encoding="utf-8")
    assert main(["bench-gate", "--trace", str(trace), "--baseline", str(base)]) == 1
    (tmp_path / "partial.json").write_text("{}", encoding="utf-8")
    assert main(["bench-gate", "--trace", str(trace), "--budgets", str(tmp_path / "partial.json")]) == 1


def test_rust_upgrader_is_selected_from_the_cli(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    binary = tmp_path / "lt-app"
    _script(binary, "raise SystemExit(0)\n")

    def upgrade(library: Path, book: Path) -> dict[str, object]:
        assert library.is_file()
        assert book.is_file()
        return {"preserved": True}

    monkeypatch.setattr("tools.release_gates.cli.run_rust_upgrade", upgrade)
    code, _stdout, stderr = _capture(
        main,
        [
            "verify-linux",
            "--binary",
            str(binary),
            "--prefix",
            str(tmp_path / "prefix"),
            "--work",
            str(tmp_path / "work"),
            "--root",
            str(ROOT),
            "--upgrader",
            "rust",
            "--offline",
            "auto",
        ],
    )
    assert code == 0, stderr


def test_cli_canary_and_module_entry(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    workspace = tmp_path / "repo"
    workspace.mkdir()
    (workspace / "Cargo.toml").write_text('gpui-kit = "=0.10.0"\n', encoding="utf-8")
    state = tmp_path / "state"
    assert main(["canary-apply", "--workspace", str(workspace), "--state", str(state), "--kit-ref", "main"]) == 0
    assert "[patch.crates-io]" in (workspace / "Cargo.toml").read_text(encoding="utf-8")
    assert main(["canary-restore", "--state", str(state)]) == 0
    assert (workspace / "Cargo.toml").read_text(encoding="utf-8") == 'gpui-kit = "=0.10.0"\n'
    summary = tmp_path / "summary.json"
    assert (
        main(
            [
                "canary-summary",
                "--check-exit",
                "0",
                "--smoke-exit",
                "0",
                "--restored",
                "true",
                "--output",
                str(summary),
            ]
        )
        == 0
    )
    assert json.loads(summary.read_text(encoding="utf-8"))["compatible"] is True
    assert main(["canary-summary", "--check-exit", "1", "--smoke-exit", "0", "--restored", "false"]) == 1
    assert main(["canary-summary", "--check-exit", "no", "--smoke-exit", "0", "--restored", "true"]) == 1
    assert main(["canary-apply", "--workspace", str(tmp_path / "missing"), "--state", str(tmp_path / "s2"), "--fast", "true"]) == 1

    import runpy

    monkeypatch.setattr(sys, "argv", ["release-gates"])
    with pytest.raises(SystemExit) as exited:
        runpy.run_module("tools.release_gates", run_name="__main__")
    assert exited.value.code == 2


def test_workflows_pin_actions_and_keep_expressions_out_of_shell():
    workflow_dir = ROOT / ".github" / "workflows"
    canary = (workflow_dir / "kit-canary.yml").read_text(encoding="utf-8")
    gates = (workflow_dir / "release-gates.yml").read_text(encoding="utf-8")
    for text in (canary, gates):
        assert "permissions:\n  contents: read\n" in text
        assert "persist-credentials: false" in text
        for pin in PINS:
            assert pin in text
        for block in _run_blocks(text):
            assert "${{" not in block
    assert 'cron: "17 6 * * *"' in canary
    assert "workflow_dispatch:" in canary
    assert "workflow_dispatch:" in gates
    assert "ubuntu-latest" in gates
    assert "macos-latest" in gates
    assert "windows-latest" in gates
    assert "verify-linux" in gates
    assert set(DEFAULT_BUDGETS) == set(METRICS)


def _run_blocks(text: str) -> list[str]:
    lines = text.splitlines()
    blocks = []
    index = 0
    while index < len(lines):
        line = lines[index]
        stripped = line.lstrip()
        if stripped.startswith("run:"):
            indent = len(line) - len(stripped)
            if stripped == "run: |":
                index += 1
                chunk = []
                while index < len(lines):
                    current = lines[index]
                    if current.strip() and (len(current) - len(current.lstrip())) <= indent:
                        break
                    chunk.append(current)
                    index += 1
                blocks.append("\n".join(chunk))
                continue
            blocks.append(stripped)
        index += 1
    return blocks


def _capture(function, argv: list[str]) -> tuple[int, str, str]:
    import io
    from contextlib import redirect_stderr, redirect_stdout

    stdout = io.StringIO()
    stderr = io.StringIO()
    with redirect_stdout(stdout), redirect_stderr(stderr):
        code = function(argv)
    return code, stdout.getvalue(), stderr.getvalue()
