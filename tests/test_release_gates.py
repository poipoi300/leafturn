"""Release-gate plans, catalog upgrade, canary restore, and soak regression."""

import builtins
import json
import os
import sqlite3
import stat
import subprocess
import sys
import types
import zipfile
from collections.abc import Mapping
from contextlib import closing
from pathlib import Path, PurePosixPath, PureWindowsPath

import pytest

from tools.release_gates import GateError
from tools.release_gates.canary import (
    FAST_GIT,
    FAST_PACKAGES,
    KIT_GIT,
    apply_canary,
    canary_matrix,
    cargo_metadata,
    compatibility_summary,
    manifests,
    packages_from_lock,
    packages_from_metadata,
    parse_spec,
    relax_kit_pin,
    require_ref,
    resolution_from_metadata_file,
    restore_canary,
    verify_resolution,
)
from tools.release_gates.channels import STEP_NAMES, channel_ids, plan, plan_all
from tools.release_gates.cli import DEFAULT_BUDGETS, main
from tools.release_gates.install import (
    CommandResult,
    _cargo_runner,
    apply_offline,
    assert_offline,
    build_portable_zip,
    desktop_exec,
    exec_token,
    extract_portable_zip,
    host_system,
    isolated_env,
    netns_available,
    require_activation,
    require_desktop,
    run_command,
    run_rust_upgrade,
    run_rust_seed,
    rust_seed_command,
    rust_upgrade_command,
    select_offline_mode,
    unexpected_leftovers,
    uninstall_prefix,
    verify_portable,
    write_activation,
    write_desktop,
)
from tools.release_gates.library_upgrade import (
    APPLICATION_ID,
    BOOKMARK_AT,
    HISTORY_ACCESS,
    catalog_sql,
    native_path_key,
    read_membership,
    seed_v1,
    upgrade_v1,
)
from tools.release_gates.soak import (
    METRICS,
    READER,
    SYNTHETIC,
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
    reader_samples_from_probe,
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
SQL_BOOK = PurePosixPath("/test books/café.cbz")
PINS = (
    "d23441a48e516b6c34aea4fa41551a30e30af803",
    "d1527c8f67ef9af357290475d4af4b0fab8f12e0",
    "cf430e030ddbb5b0abf93d22962f4752f3646cd9",
)


@pytest.fixture
def portable_script(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """Run the staged test payload through Python on every host."""

    payload = tmp_path / ("lt-app.exe" if os.name == "nt" else "lt-app")

    def launch(argv: list[str], env: Mapping[str, str]) -> CommandResult:
        if argv[-1] == "--help":
            *wrapper, staged, flag = argv
            assert Path(staged).name == payload.name
            assert os.access(staged, os.X_OK)
            return run_command([*wrapper, sys.executable, staged, flag], env)
        return run_command(argv, env)

    monkeypatch.setattr("tools.release_gates.install.run_command", launch)
    return payload


def _row(**overrides: object) -> dict[str, object]:
    sample = {
        "probe_kind": READER,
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
    macos = plan("macos-dmg")
    assert macos[1].commands[0].endswith("/Support/lsregister")
    assert macos[1].commands[1:] == ("-f", "{app}")
    appimage = plan("linux-appimage")
    assert appimage[3].commands == ("install", "-D", "-m", "0755", "{artifact}", "{installed}")
    windows = plan("windows-msi-msix")
    assert windows[0].commands[:2] == ("msiexec", "/i")
    assert windows[1].commands[2:] == (
        r"HKCU\Software\Classes\.cbz\OpenWithProgids",
        "/v",
        "Leafturn.Archive.CBZ",
    )
    assert windows[3].commands == ("msiexec", "/i", "{newer-artifact}", "/qn")
    assert windows[2].commands == ("{installed}", "--", "{book}")
    assert windows[0].alternate[:2] == ("Add-AppxPackage", "-Path")
    assert windows[1].alternate[:2] == ("Get-AppxPackage", "-Name")
    assert windows[4].alternate[0] == "Remove-AppxPackage"
    portable = plan("windows-portable-zip")
    assert portable[1].commands == ("{prefix}\\lt-app.exe", "--portable", "--", "{book}")
    assert portable[2].commands == ("{prefix}\\lt-app.exe", "--portable", "--", "{book}")
    assert portable[3].commands[2] == "{newer-artifact}"
    assert portable[4].commands == ("Remove-Item", "-LiteralPath", "{bundled-files}")
    with pytest.raises(GateError, match="unknown channel other"):
        plan("other")


def test_version_one_library_keeps_history_and_gains_a_bookmark(tmp_path: Path):
    library = tmp_path / "nested" / "library.sqlite"
    seed_v1(library, SQL_BOOK, SQL)
    before = read_membership(library)
    assert before["schema"] == 1
    assert before["application_id"] == APPLICATION_ID
    assert before["history"] == [(1, HISTORY_ACCESS)]
    assert before["bookmarks"] == []
    with closing(sqlite3.connect(library)) as connection:
        stored = connection.execute("SELECT mapped_path FROM book").fetchone()[0]
    assert json.loads(stored) == {"Unix": list(os.fsencode(SQL_BOOK))}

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
        seed_v1(library, PurePosixPath("book.cbz"), SQL)
    seed_v1(library, SQL_BOOK, SQL)
    connection = sqlite3.connect(library)
    connection.execute("DELETE FROM history")
    connection.commit()
    connection.close()
    with pytest.raises(GateError, match="no history"):
        upgrade_v1(library, SQL)


def test_sql_upgrade_fails_when_history_does_not_survive(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    library = tmp_path / "library.sqlite"
    seed_v1(library, SQL_BOOK, SQL)
    real = read_membership

    def hide_history(path: Path) -> dict[str, object]:
        found = real(path)
        if found["schema"] == 2:
            return {**found, "history": []}
        return found

    monkeypatch.setattr("tools.release_gates.library_upgrade.read_membership", hide_history)
    with pytest.raises(GateError, match="changed membership"):
        upgrade_v1(library, SQL)


def test_portable_install_upgrades_offline_and_leaves_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, portable_script: Path
):
    out = tmp_path / "child-env.json"
    portable_script.write_text(
        "import json, os, sys\n"
        "from pathlib import Path\n"
        f"Path({str(out)!r}).write_text(json.dumps(dict(os.environ)))\n"
        "raise SystemExit(0)\n",
        encoding="utf-8",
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
            str(portable_script),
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
    assert child["HTTP_PROXY" if os.name == "nt" else "http_proxy"] == "http://127.0.0.1:9"
    assert child["HTTPS_PROXY"] == "http://127.0.0.1:9"
    assert "WAYLAND_DISPLAY" not in child
    assert "DISPLAY" not in child
    assert "PULSE_SERVER" not in child
    assert child["HOME"] == str(work / "home")
    assert child["PIPEWIRE_REMOTE"].endswith("no-pipewire")
    runtime = Path(child["XDG_RUNTIME_DIR"])
    assert runtime == work / "runtime"


def test_failed_open_and_a_rewritten_library_still_remove_the_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, portable_script: Path
):
    portable_script.write_text("raise SystemExit(1)\n", encoding="utf-8")
    prefix = tmp_path / "prefix"
    code, _stdout, stderr = _capture(
        main,
        [
            "verify-linux",
            "--binary",
            str(portable_script),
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

    portable_script.write_text("raise SystemExit(0)\n", encoding="utf-8")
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
            binary=portable_script,
            prefix=prefix,
            work=tmp_path / "rewrite",
            prepare=lambda library, _book: seed_v1(library, SQL_BOOK, SQL),
            upgrader=lambda library, book: upgrade_v1(library, SQL),
            offline_mode="proxy",
        )
    assert not prefix.exists()


def test_upgrade_rejection_and_archive_edges(tmp_path: Path, portable_script: Path):
    portable_script.write_text("raise SystemExit(0)\n", encoding="utf-8")
    prefix = tmp_path / "prefix"
    with pytest.raises(GateError, match="did not preserve"):
        verify_portable(
            binary=portable_script,
            prefix=prefix,
            work=tmp_path / "work",
            prepare=lambda library, _book: library.write_bytes(b"v1"),
            upgrader=lambda _library, _book: {"preserved": False},
            offline_mode="proxy",
        )
    assert not prefix.exists()

    hostile = tmp_path / "hostile.zip"
    # Every host refuses the names that any host would resolve outside the prefix.
    for member in ("../evil", "/tmp/evil", "C:evil", "C:/evil", "//server/share/evil", "sub/..@x"):
        with zipfile.ZipFile(hostile, "w") as archive:
            archive.writestr(member, b"x")
        # ZipInfo drops everything from a NUL on, so put it in the raw headers.
        hostile.write_bytes(hostile.read_bytes().replace(b"..@x", b"..\0x"))
        with pytest.raises(GateError, match="escapes"):
            extract_portable_zip(hostile, tmp_path / "out")
    empty = tmp_path / "empty.zip"
    with zipfile.ZipFile(empty, "w") as archive:
        archive.writestr("readme.txt", b"x")
    with pytest.raises(GateError, match="did not contain lt-app"):
        extract_portable_zip(empty, tmp_path / "out3")


def test_auto_offline_uses_the_selected_mode(tmp_path: Path):
    binary = tmp_path / "lt-app"
    binary.write_bytes(b"test binary")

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

    prefix = tmp_path / "gone"
    assert uninstall_prefix(prefix) == []
    prefix.mkdir()
    (prefix / "lt-app").write_bytes(b"x")
    monkeypatch.setattr("tools.release_gates.install.shutil.rmtree", lambda *_args, **_kwargs: None)
    with pytest.raises(GateError, match="uninstall left"):
        uninstall_prefix(prefix)
    assert prefix.exists()


@pytest.mark.skipif(os.name != "posix", reason="Windows uses ACLs instead of POSIX mode bits")
def test_isolated_runtime_is_owner_only(tmp_path: Path):
    runtime = tmp_path / "runtime"
    isolated_env(tmp_path / "home", runtime)
    assert stat.S_IMODE(runtime.stat().st_mode) == 0o700


def test_uninstall_detects_dangling_symlinks(tmp_path: Path):
    alias = tmp_path / "alias"
    try:
        alias.symlink_to(tmp_path / "missing")
    except OSError as error:
        if getattr(error, "winerror", None) == 1314:
            pytest.skip("Windows account lacks the privilege to create a symbolic link")
        raise
    assert unexpected_leftovers(tmp_path) == [alias]


def test_rust_upgrade_report_is_parsed_and_rejected(tmp_path: Path):
    library = tmp_path / "library.sqlite"
    book = tmp_path / "book.cbz"
    seed = rust_seed_command(library, book)
    assert seed[seed.index("--") :] == [
        "--",
        "gates",
        "seed",
        "--library",
        os.fspath(library),
        "--book",
        os.fspath(book),
    ]

    def accept_seed(_argv: list[str]) -> CommandResult:
        return CommandResult(0, '{"seeded":true}\n', "")

    run_rust_seed(Path("library"), Path("book"), accept_seed)
    with pytest.raises(GateError, match="boom"):
        run_rust_seed(Path("library"), Path("book"), lambda _argv: CommandResult(1, "", "boom"))
    with pytest.raises(GateError, match="xtask gates seed failed"):
        run_rust_seed(Path("library"), Path("book"), lambda _argv: CommandResult(2, "", "  "))

    command = rust_upgrade_command(library, book)
    assert command[command.index("--"):] == [
        "--",
        "gates",
        "upgrade",
        "--library",
        os.fspath(library),
        "--book",
        os.fspath(book),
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
    run_rust_seed(Path("library"), Path("book"))


def test_canary_patch_restores_the_original_bytes(tmp_path: Path):
    workspace = tmp_path / "repo"
    nested = workspace / "spike"
    nested.mkdir(parents=True)
    original = 'gpui-kit = { version = "=0.10.0", features = ["profiler"] }\n'
    (workspace / "Cargo.toml").write_text("[workspace]\n" + original, encoding="utf-8")
    nested_original = (
        'gpui-kit = "=0.10.0"\n'
        "\n"
        "[dev-dependencies]\n"
        'gpui-kit = { version = "=0.10.0", features = ["test-support"] }\n'
        'xim = { version = "0.6", features = ["x11rb-server"] }\n'
    )
    (nested / "Cargo.toml").write_text(nested_original, encoding="utf-8")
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
    assert 'branch = "main"' in patched
    assert FAST_GIT not in patched
    assert "feature/fast" not in patched
    for name in FAST_PACKAGES:
        assert f"{name} = " not in patched
    nested_text = (nested / "Cargo.toml").read_text(encoding="utf-8")
    assert nested_text.count('"gpui-fast"') == 2
    assert 'gpui-kit = { version = ">=0.10.0", features = ["gpui-fast"] }' in nested_text
    assert 'features = ["test-support", "gpui-fast"]' in nested_text
    assert 'features = ["x11rb-server"]' in nested_text
    assert '"gpui-fast"' in patched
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
    assert (nested / "Cargo.toml").read_text(encoding="utf-8") == nested_original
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
    assert "gpui-fast feature" not in json.dumps(
        compatibility_summary(
            parse_spec("main", "false", "main"),
            check_exit=0,
            smoke_exit=0,
            restored=True,
            resolved=True,
        )
    )
    summary = compatibility_summary(
        parse_spec("main", "true", "main"),
        check_exit=0,
        smoke_exit=0,
        restored=True,
        resolved=True,
    )
    assert summary["compatible"] is True
    assert summary["resolved"] is True
    assert summary["gpui_pre"] == (
        "gpui-kit gpui-fast feature; those crates resolve from the kit manifest"
    )
    assert summary["packages"] == ["gpui-kit", *FAST_PACKAGES]
    ignored = compatibility_summary(
        parse_spec("main", "true", "main"),
        check_exit=0,
        smoke_exit=0,
        restored=True,
        resolved=False,
    )
    assert ignored["compatible"] is False
    failed_summary = compatibility_summary(
        parse_spec("main", "false", "main"),
        check_exit=1,
        smoke_exit=0,
        restored=False,
        resolved=False,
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
    assert [sample["t_s"] for sample in samples] == [0.0, 0.2, 0.4, 0.5]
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
            {"t_s": 1, "idle_wakeups": 2, "idle": True},
            {"t_s": 2, "idle_wakeups": 80, "idle": False},
            {"t_s": 4, "idle_wakeups": 200, "idle": True},
            {"t_s": 6, "idle_wakeups": 204, "idle": True},
        ]
    ) == 2
    assert wakeup_rate(
        [
            {"t_s": 0, "idle_wakeups": None, "idle": None},
            {"t_s": 1, "idle_wakeups": 1, "idle": True},
        ]
    ) is None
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
    monkeypatch.setattr(os, "sysconf", lambda _name: 4096, raising=False)
    assert counters_from(statm, status_path) == (8 * 4096, 42)
    missing = counters_from(tmp_path / "absent-statm", tmp_path / "absent-status")
    assert missing[1] is None
    assert missing[0] is None or missing[0] >= 0

    resource = types.SimpleNamespace(
        RUSAGE_SELF=0,
        getrusage=lambda _flag: types.SimpleNamespace(ru_maxrss=12),
    )
    monkeypatch.setitem(sys.modules, "resource", resource)
    monkeypatch.setattr(sys, "platform", "darwin")
    assert portable_counters() == (12, None)
    monkeypatch.setattr(sys, "platform", "linux")
    assert portable_counters() == (12 * 1024, None)
    monkeypatch.delitem(sys.modules, "resource")
    real_import = builtins.__import__

    def blocked(name, globals=None, locals=None, fromlist=(), level=0):
        if name == "resource":
            raise ImportError("absent")
        return real_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", blocked)
    assert portable_counters() == (None, None)

    if Path("/proc/self/statm").is_file():
        rss, wakeups = host_counters()
        assert rss is not None and rss > 0
        assert wakeups is not None and wakeups >= 0
    sample = sample_host(12.5)
    assert sample["probe_kind"] == SYNTHETIC
    assert sample["harness_launch_ms"] == 12.5
    assert "first_preview_ms" not in sample
    assert "spread_turn_ms" not in sample
    assert float(sample["harness_hash_ms"]) >= 0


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
            "--harness-launch-ms",
            "3",
        ],
    )
    assert code == 0
    assert (tmp_path / "soak.jsonl.checkpoint").is_file()
    assert load_jsonl(trace)[0]["harness_launch_ms"] == 3
    assert load_jsonl(trace)[0]["probe_kind"] == SYNTHETIC
    assert "first_preview_ms" not in load_jsonl(trace)[0]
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
    assert main(["bench-gate", "--trace", str(trace)]) == 1
    out = tmp_path / "bench.json"
    assert (
        main(["bench-gate", "--trace", str(trace), "--allow-self-baseline", "--json-out", str(out)])
        == 0
    )
    saved = json.loads(out.read_text(encoding="utf-8"))
    assert saved["failed"] is False
    assert saved["rows"][0]["delta"] == 0

    low = [
        _row(t_s=0, first_preview_ms=100, spread_turn_ms=100, rss_bytes=100, idle_wakeups=0),
        _row(t_s=1, first_preview_ms=100, spread_turn_ms=100, rss_bytes=100, idle_wakeups=100),
    ]
    _trace(tmp_path / "low.jsonl", low)
    low_metrics = tmp_path / "low-metrics.json"
    assert (
        main(
            [
                "bench-gate",
                "--trace",
                str(tmp_path / "low.jsonl"),
                "--allow-self-baseline",
                "--json-out",
                str(low_metrics),
            ]
        )
        == 0
    )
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
    assert main(["bench-gate", "--trace", str(tmp_path / "huge.jsonl"), "--allow-self-baseline"]) == 1
    assert main(["bench-gate", "--trace", str(trace), "--allow-self-baseline", "--threshold", "0"]) == 1
    base.write_text("[]", encoding="utf-8")
    assert main(["bench-gate", "--trace", str(trace), "--baseline", str(base)]) == 1
    (tmp_path / "partial.json").write_text("{}", encoding="utf-8")
    assert (
        main(
            [
                "bench-gate",
                "--trace",
                str(trace),
                "--allow-self-baseline",
                "--budgets",
                str(tmp_path / "partial.json"),
            ]
        )
        == 1
    )


def test_rust_upgrader_is_selected_from_the_cli(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, portable_script: Path
):
    portable_script.write_text("raise SystemExit(0)\n", encoding="utf-8")

    def upgrade(library: Path, book: Path, *, root: Path | None = None) -> dict[str, object]:
        assert library.is_file()
        assert book.is_file()
        assert root == ROOT
        return {"preserved": True}

    def seed(library: Path, book: Path, *, root: Path | None = None) -> None:
        assert book.is_file()
        assert root == ROOT
        library.parent.mkdir(parents=True, exist_ok=True)
        library.write_bytes(b"v1")

    def python_seed(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("rust upgrader must seed through xtask")

    monkeypatch.setattr("tools.release_gates.cli.run_rust_upgrade", upgrade)
    monkeypatch.setattr("tools.release_gates.cli.run_rust_seed", seed)
    monkeypatch.setattr("tools.release_gates.cli.seed_v1", python_seed)
    code, _stdout, stderr = _capture(
        main,
        [
            "verify-linux",
            "--binary",
            str(portable_script),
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
                "--resolved",
                "true",
                "--output",
                str(summary),
            ]
        )
        == 0
    )
    assert json.loads(summary.read_text(encoding="utf-8"))["compatible"] is True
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
                "--resolved",
                "false",
            ]
        )
        == 1
    )
    assert (
        main(
            [
                "canary-summary",
                "--check-exit",
                "1",
                "--smoke-exit",
                "0",
                "--restored",
                "false",
                "--resolved",
                "true",
            ]
        )
        == 1
    )
    assert main(["canary-summary", "--check-exit", "no", "--smoke-exit", "0", "--restored", "true", "--resolved", "true"]) == 1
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
    assert "verify-portable" in gates
    assert "--check-probe" in gates
    assert "--harness-launch-ms" in gates
    assert "--allow-self-baseline" in gates
    assert "--allow-synthetic" in gates
    assert "canary-matrix" in canary
    assert "fromJSON(needs.prepare.outputs.matrix)" in canary
    assert "canary-verify" in canary
    assert "--resolved" in canary
    for line in _job_level_ifs(canary):
        assert "matrix." not in line
    assert _job_level_ifs(canary) == []
    assert set(DEFAULT_BUDGETS) == set(METRICS)


def test_review_contracts_for_canary_soak_and_packages(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    assert relax_kit_pin('gpui-kit = "=1.2.3-rc.1"\n') == 'gpui-kit = ">=1.2.3-rc.1"\n'
    assert relax_kit_pin('gpui-kit = "=0.10"\n') == 'gpui-kit = "=0.10"\n'
    enabled = relax_kit_pin('gpui-kit = "=9.8.7"\n', fast=True)
    assert 'version = ">=9.8.7"' in enabled
    assert enabled.count('"gpui-fast"') == 1
    assert relax_kit_pin(enabled, fast=True).count('"gpui-fast"') == 1
    table = relax_kit_pin('gpui-kit = { version = "=0.2.0" }\n', fast=True)
    assert 'features = ["gpui-fast"]' in table
    empty = relax_kit_pin('gpui-kit = { version = ">=0.2.0", features = [] }\n', fast=True)
    assert '"gpui-fast"' in empty
    assert relax_kit_pin("no pin\n", fast=True) == "no pin\n"

    assert [item["id"] for item in canary_matrix("schedule", "")["include"]] == ["kit-main", "gpui-fast"]
    assert canary_matrix("workflow_dispatch", "false")["include"] == [{"id": "kit-main", "fast": "false"}]
    assert [item["id"] for item in canary_matrix("workflow_dispatch", "true")["include"]] == [
        "kit-main",
        "gpui-fast",
    ]
    monkeypatch.setenv("EVENT_NAME", "workflow_dispatch")
    monkeypatch.setenv("INCLUDE_FAST", "false")
    assert json.loads(_capture(main, ["canary-matrix"])[1])["include"] == [
        {"id": "kit-main", "fast": "false"}
    ]
    bait = "jobs:\n  canary:\n    if: ${{ matrix.fast == 'false' }}\n    steps:\n      - if: success()\n"
    assert any("matrix." in line for line in _job_level_ifs(bait))

    registry = "registry+https://github.com/rust-lang/crates.io-index"
    fast = parse_spec("main", "true", "main")
    with pytest.raises(GateError, match="not selected"):
        verify_resolution(
            [
                {"name": "gpui-kit", "source": registry},
                {"name": "gpui-fast", "source": f"git+{FAST_GIT}#1"},
            ],
            fast,
        )
    git_kit = f"git+{KIT_GIT}?branch=main#abc"
    packages = [
        {"name": "gpui-kit", "source": registry},
        {"name": "gpui-kit", "source": git_kit},
        {"name": "skipped", "source": ""},
        {"name": "gpui-fast", "source": registry},
        {"name": "gpui-fast-platform", "source": registry},
        {"name": "gpui-fast-web", "source": registry},
    ]
    resolved = verify_resolution(packages, fast)
    assert KIT_GIT in resolved["gpui-kit"]
    assert resolved["gpui-fast"] == registry
    assert resolved["gpui-fast-platform"] == registry
    assert resolved["gpui-fast-web"] == registry
    assert KIT_GIT in verify_resolution([packages[1], packages[0], *packages[2:]], fast)["gpui-kit"]
    with pytest.raises(GateError, match="gpui-fast-web"):
        verify_resolution(packages[:-1], fast)
    lock = '[[package]]\nname = "gpui-kit"\nsource = "' + registry + '"\n'
    with pytest.raises(GateError, match="not selected"):
        verify_resolution(packages_from_lock(lock), parse_spec("main", "false", "main"))
    meta = tmp_path / "meta.json"
    meta.write_text(json.dumps({"packages": packages}), encoding="utf-8")
    assert KIT_GIT in resolution_from_metadata_file(meta, fast)["gpui-kit"]
    assert main(["canary-verify", "--metadata", str(meta), "--fast", "true"]) == 0
    (tmp_path / "Cargo.lock").write_text(lock, encoding="utf-8")
    assert main(["canary-verify", "--lock", str(tmp_path / "Cargo.lock")]) == 1
    meta.write_text("[]", encoding="utf-8")
    with pytest.raises(GateError, match="metadata object"):
        resolution_from_metadata_file(meta, fast)
    with pytest.raises(GateError, match="no packages"):
        packages_from_metadata({"packages": "no"})
    with pytest.raises(GateError, match="metadata exploded"):
        cargo_metadata(tmp_path, subprocess.CompletedProcess(["cargo"], 1, "", "metadata exploded"))
    with pytest.raises(GateError, match="object"):
        cargo_metadata(tmp_path, subprocess.CompletedProcess(["cargo"], 0, "[]", ""))
    with pytest.raises(GateError, match="cargo metadata failed"):
        cargo_metadata(tmp_path, subprocess.CompletedProcess(["cargo"], 1, "", "  "))

    def fake_metadata(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert kwargs["cwd"] == tmp_path
        return subprocess.CompletedProcess(argv, 0, '{"packages": []}', "")

    monkeypatch.setattr("tools.release_gates.canary.subprocess.run", fake_metadata)
    assert cargo_metadata(tmp_path)["packages"] == []
    monkeypatch.setattr("tools.release_gates.cli.cargo_metadata", lambda _workspace: {"packages": packages})
    assert main(["canary-verify", "--workspace", str(tmp_path), "--fast", "true"]) == 0
    monkeypatch.setattr("tools.release_gates.cli.cargo_metadata", lambda _workspace: {})
    assert main(["canary-verify", "--workspace", str(tmp_path), "--fast", "false"]) == 1

    workspace = tmp_path / "rollback"
    workspace.mkdir()
    original = 'gpui-kit = "=0.9.1"\n'
    (workspace / "Cargo.toml").write_text(original, encoding="utf-8")
    real_write = Path.write_text

    def boom(self: Path, data: str, *args: object, **kwargs: object) -> int:
        if self.name == "config.toml" and "git-fetch-with-cli" in data:
            raise OSError("disk full")
        return real_write(self, data, *args, **kwargs)

    monkeypatch.setattr(Path, "write_text", boom)
    with pytest.raises(GateError, match="rolled back"):
        apply_canary(workspace, parse_spec("main", "false", "main"), tmp_path / "rollback-state")
    assert (workspace / "Cargo.toml").read_text(encoding="utf-8") == original
    assert not (tmp_path / "rollback-state" / "canary-state.json").exists()
    assert not (workspace / ".cargo").exists()

    seen: dict[str, object] = {}

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        seen["cwd"] = kwargs.get("cwd")
        return subprocess.CompletedProcess(argv, 0, '{"preserved": true}', "")

    monkeypatch.setattr("tools.release_gates.install.subprocess.run", fake_run)
    root = tmp_path / "workspace"
    assert run_rust_upgrade(Path("library"), Path("book"), root=root)["preserved"] is True
    assert seen["cwd"] == root

    assert json.loads(native_path_key(PurePosixPath("/tmp/a/../b/./c"))) == {
        "Unix": list(os.fsencode("/tmp/b/c"))
    }
    assert json.loads(native_path_key(PurePosixPath("/../leafturn.cbz"))) == {
        "Unix": list(os.fsencode("/leafturn.cbz"))
    }
    assert exec_token('Exec="unterminated') == "unterminated"
    encoded = native_path_key(PurePosixPath("/tmp/café.cbz"))
    assert "\\u" not in encoded
    assert json.loads(encoded) == {"Unix": list(os.fsencode("/tmp/café.cbz"))}
    with pytest.raises(GateError, match="xtask"):
        native_path_key(PureWindowsPath("C:/book.cbz"))

    for value in (float("nan"), float("inf"), True, "12"):
        with pytest.raises(GateError, match="finite"):
            require_checkpoint_interval(value)  # type: ignore[arg-type]
    with pytest.raises(GateError, match="finite"):
        require_sample_interval(float("nan"), 1)
    with pytest.raises(GateError, match="finite"):
        run_soak(
            trace=tmp_path / "nan.jsonl",
            duration=float("nan"),
            checkpoint_interval=1,
            sample_interval=1,
            sample=lambda: {},
            clock=lambda: 0.0,
            sleep=lambda _seconds: None,
        )
    with pytest.raises(GateError, match="finite"):
        derive_metrics([_row(t_s=float("nan")), _row(t_s=1)])
    with pytest.raises(GateError, match="finite"):
        judge(_numbers(1), _numbers(1), _numbers(1), threshold=float("nan"))
    infinite = _numbers(1)
    infinite["rss_ceiling_bytes"] = float("inf")
    with pytest.raises(GateError, match="finite"):
        judge(infinite, _numbers(1), _numbers(10))

    def _flat(growth: float) -> dict[str, float]:
        row = _numbers(100)
        row["memory_growth_bytes_per_hour"] = growth
        return row

    ceilings = _numbers(10**9)
    shrinking = judge(_flat(-800), _flat(-1000), ceilings)
    growth = next(row for row in shrinking if row.metric == "memory_growth_bytes_per_hour")
    assert growth.regression is False
    assert growth.delta is not None
    assert float(growth.delta) == pytest.approx(0.2)
    climbing = judge(_flat(1000), _flat(-1000), ceilings)
    climbed = next(row for row in climbing if row.metric == "memory_growth_bytes_per_hour")
    assert climbed.regression is True
    assert growth_per_hour(
        [{"t_s": 0, "rss_bytes": 2000}, {"t_s": 3600, "rss_bytes": 1000}]
    ) == pytest.approx(-1000)
    assert growth_per_hour([{"t_s": 0, "rss_bytes": None}, {"t_s": 1, "rss_bytes": 1}]) is None
    with pytest.raises(GateError, match="memory growth must be finite"):
        growth_per_hour([{"t_s": 0, "rss_bytes": 1e308}, {"t_s": 3600, "rss_bytes": -1e308}])
    with pytest.raises(GateError, match="monotonic"):
        wakeup_rate(
            [
                {"t_s": 0, "idle_wakeups": 5, "idle": True},
                {"t_s": 1, "idle_wakeups": 4, "idle": True},
            ]
        )
    with pytest.raises(GateError, match="finite"):
        wakeup_rate(
            [
                {"t_s": 0, "idle_wakeups": 0, "idle": True},
                {"t_s": 1, "idle_wakeups": float("inf"), "idle": True},
            ]
        )
    with pytest.raises(GateError, match="span is zero"):
        wakeup_rate(
            [
                {"t_s": 0, "idle_wakeups": 0, "idle": False},
                {"t_s": 1, "idle_wakeups": 5, "idle": True},
            ]
        )
    unavailable = _numbers(1)
    unavailable["idle_wakeup_hz"] = None
    rows = judge(unavailable, _numbers(1), _numbers(10))
    wake = next(row for row in rows if row.metric == "idle_wakeup_hz")
    assert wake.result == "UNAVAILABLE"
    assert failed(rows) is True
    assert failed(rows, allow_unavailable=True) is False
    assert "n/a" in format_table(rows)
    bare = _numbers(1)
    baseline = dict(bare)
    baseline["rss_ceiling_bytes"] = None
    tight = _numbers(10)
    tight["rss_ceiling_bytes"] = 0
    rss = next(row for row in judge(bare, baseline, tight) if row.metric == "rss_ceiling_bytes")
    assert rss.result == "BUDGET"
    assert rss.baseline is None
    synthetic = [
        {
            "probe_kind": SYNTHETIC,
            "t_s": 0,
            "rss_bytes": 10,
            "idle_wakeups": 0,
            "idle": True,
            "harness_launch_ms": 1,
            "harness_hash_ms": 0.1,
        },
        {
            "probe_kind": SYNTHETIC,
            "t_s": 1,
            "rss_bytes": 10,
            "idle_wakeups": 1,
            "idle": True,
            "harness_launch_ms": 1,
            "harness_hash_ms": 0.2,
        },
    ]
    derived = derive_metrics(synthetic)
    assert derived["probe_kind"] == SYNTHETIC
    assert derived["first_preview_ms"] is None
    assert derived["warm_spread_turn_p95_ms"] is None
    assert derived["idle_wakeup_hz"] == 1
    with pytest.raises(GateError, match="mixes"):
        derive_metrics([_row(), {**_row(t_s=1), "probe_kind": SYNTHETIC}])
    synth = tmp_path / "synthetic.jsonl"
    _trace(synth, synthetic)
    assert main(["bench-gate", "--trace", str(synth), "--allow-self-baseline"]) == 1
    assert main(["bench-gate", "--trace", str(synth), "--allow-self-baseline", "--allow-synthetic"]) == 0

    state = {"t": 0.0}
    slept: list[float] = []

    def clock() -> float:
        return state["t"]

    def sleep(seconds: float) -> None:
        slept.append(seconds)
        state["t"] += seconds

    marks: list[tuple[float, bool]] = []

    def snapshot(path: Path, checkpoint: Path, final: bool) -> None:
        marks.append((state["t"], final))
        write_snapshot(path, checkpoint, final)

    duration = 300.0
    samples = run_soak(
        trace=tmp_path / "gap.jsonl",
        duration=duration,
        checkpoint_interval=120,
        sample_interval=90,
        sample=lambda: {"n": 1},
        clock=clock,
        sleep=sleep,
        snapshot=snapshot,
    )
    times = [float(sample["t_s"]) for sample in samples]
    assert times[-1] <= duration
    assert state["t"] <= duration
    assert 120 in times
    assert marks[0][0] <= 120
    gaps = [later - earlier for (earlier, _final), (later, _again) in zip(marks, marks[1:], strict=False)]
    assert gaps
    assert max(gaps) <= 120
    assert max(slept) <= 90

    probe = [
        {"summary": True, "first_preview_ms": [15.5], "input_to_paint_ms": {"n": 4, "p95": 99}, "rss_bytes": 999},
        {"input_to_paint_ms": {"n": 0, "p95": 1}, "milestones": [["complete", 1]]},
        {
            "milestones": [["preview", 15.5], ["complete", 40.0]],
            "input_to_paint_ms": {"n": 3, "p50": 1, "p95": 4, "p99": 5, "max": 6},
        },
        {
            "input_to_paint_ms": {"n": 3, "p50": 1, "p95": 9, "p99": 10, "max": 11},
            "rss_bytes": 100,
            "idle_wakeups": 2,
        },
    ]
    ingested = reader_samples_from_probe(probe)
    assert ingested[0]["probe_kind"] == READER
    assert ingested[0]["first_preview_ms"] == 15.5
    assert ingested[0]["spread_turn_ms"] == 4
    assert ingested[1]["spread_turn_ms"] == 9
    assert ingested[0]["rss_bytes"] is None
    assert ingested[1]["rss_bytes"] == 100
    assert derive_metrics(ingested)["warm_spread_turn_p95_ms"] == 9
    assert derive_metrics(ingested)["rss_ceiling_bytes"] is None
    assert reader_samples_from_probe([_row(), _row(t_s=1, spread_turn_ms=8)])[1]["spread_turn_ms"] == 8
    with pytest.raises(GateError, match="no first preview"):
        reader_samples_from_probe([{"input_to_paint_ms": {"n": 1, "p95": 1}}])
    with pytest.raises(GateError, match="warm spread"):
        reader_samples_from_probe(
            [{"summary": True, "first_preview_ms": [1.0], "input_to_paint_ms": {"n": 4, "p95": 9}}]
        )
    one_second = reader_samples_from_probe(
        [
            {
                "t": 1,
                "milestones": [["preview", 12.0]],
                "input_to_paint_ms": {"n": 2, "p95": 7},
                "rss_bytes": 10,
                "idle_wakeups": 1,
            },
            {
                "summary": True,
                "first_preview_ms": [12.0],
                "input_to_paint_ms": {"n": 8, "p95": 99},
                "rss_bytes": 999,
                "idle_wakeups": 50,
            },
        ]
    )
    assert len(one_second) == 1
    assert one_second[0]["first_preview_ms"] == 12.0
    assert one_second[0]["t_s"] == 1.0
    assert one_second[0]["spread_turn_ms"] == 7
    assert one_second[0]["rss_bytes"] == 10
    scalar = reader_samples_from_probe(
        [
            {"first_preview_ms": 3, "input_to_paint_ms": 4, "milestones": [["complete", 1]]},
            {"first_preview_ms": False, "input_to_paint_ms": "nope", "spread_turn_ms": 8},
        ]
    )
    assert scalar[0]["spread_turn_ms"] == 4
    assert scalar[1]["spread_turn_ms"] == 8
    probe_path = tmp_path / "probe.jsonl"
    _trace(probe_path, probe)
    code, stdout, stderr = _capture(
        main,
        ["soak", "--trace", str(tmp_path / "from-probe.jsonl"), "--probe-jsonl", str(probe_path)],
    )
    assert code == 0, stderr
    assert "reader-probe" in stdout
    saved = load_jsonl(tmp_path / "from-probe.jsonl")
    assert saved[0]["probe_kind"] == READER
    assert "harness_hash_ms" not in saved[0]
    assert "first_preview_ms" in saved[0]

    spaced = tmp_path / "My Books" / "lt-app"
    spaced.parent.mkdir()
    spaced.write_bytes(b"x")
    desktop = tmp_path / "spaced.desktop"
    write_desktop(desktop, spaced)
    assert desktop_exec(spaced).startswith('"')
    assert exec_token("Exec=" + desktop_exec(spaced) + " %f") == str(spaced)
    require_desktop(desktop, spaced)
    trap = tmp_path / "trap.desktop"
    trap.write_text(
        "[Desktop Entry]\nType=Application\nExec=/opt/lt-app-extra %f\nMimeType=application/zip;\n",
        encoding="utf-8",
    )
    with pytest.raises(GateError, match="does not activate"):
        require_desktop(trap, Path("/opt/lt-app"))
    odd = Path('C:\\Program Files\\lt-app')
    assert exec_token("Exec=" + desktop_exec(odd) + " %f") == str(odd)

    binary = tmp_path / "lt-app"
    binary.write_bytes(b"bin")
    mac = write_activation(tmp_path / "mac-prefix", binary, "macos")
    require_activation(mac, binary, "macos")
    assert "CFBundleExecutable" in mac.read_text(encoding="utf-8")
    windows = write_activation(tmp_path / "win-prefix", binary, "windows")
    assert windows.name == "Leafturn.Book.progid"
    require_activation(windows, binary, "windows")
    windows.write_text("nope\n", encoding="utf-8")
    with pytest.raises(GateError, match="does not activate"):
        require_activation(windows, binary, "windows")
    with pytest.raises(GateError, match="unknown activation"):
        write_activation(tmp_path / "nope", binary, "plan9")
    assert host_system("darwin") == "macos"
    assert host_system("win32") == "windows"
    assert host_system("linux") == "linux"

    other = tmp_path / "leafturn"
    other.write_bytes(b"x")
    with pytest.raises(GateError, match="lt-app"):
        build_portable_zip(other, tmp_path / "bad-name.zip")
    linked = tmp_path / "link.zip"
    info = zipfile.ZipInfo("lt-app")
    info.external_attr = stat.S_IFLNK << 16
    with zipfile.ZipFile(linked, "w") as archive:
        archive.writestr(info, "/tmp/elsewhere")
    with pytest.raises(GateError, match="escapes"):
        extract_portable_zip(linked, tmp_path / "link-out")
    slashed = tmp_path / "slash.zip"
    with zipfile.ZipFile(slashed, "w") as archive:
        archive.writestr("sub/lt-app", b"x")
    # Write the original member spelling into both ZIP headers on every host.
    slashed.write_bytes(slashed.read_bytes().replace(b"sub/lt-app", b"sub\\lt-app"))
    with pytest.raises(GateError, match="escapes"):
        extract_portable_zip(slashed, tmp_path / "slash-out")

    def runner(argv: list[str], _env: dict[str, str]) -> CommandResult:
        if "1.1.1.1" in " ".join(argv):
            return CommandResult(1, "", "refused")
        if "--probe" in argv:
            return CommandResult(2, "", "error: unknown reader scenario nope")
        return CommandResult(0, "", "")

    report = verify_portable(
        binary=binary,
        prefix=tmp_path / "win-install",
        work=tmp_path / "win-work",
        prepare=lambda library, _book: library.write_bytes(b"v1"),
        upgrader=lambda _library, _book: {"preserved": True},
        runner=runner,
        offline_mode="proxy",
        system="windows",
        check_probe=True,
    )
    assert report["system"] == "windows"
    assert report["probe_parser"] is True
    mac_report = verify_portable(
        binary=binary,
        prefix=tmp_path / "mac-install",
        work=tmp_path / "mac-work",
        prepare=lambda library, _book: library.write_bytes(b"v1"),
        upgrader=lambda _library, _book: {"preserved": True},
        runner=runner,
        offline_mode="proxy",
        system="macos",
        check_probe=True,
    )
    assert mac_report["probe_parser"] is True

    def silent(argv: list[str], _env: dict[str, str]) -> CommandResult:
        if "1.1.1.1" in " ".join(argv):
            return CommandResult(1, "", "refused")
        return CommandResult(0, "", "usage")

    with pytest.raises(GateError, match="unknown scenario"):
        verify_portable(
            binary=binary,
            prefix=tmp_path / "silent",
            work=tmp_path / "silent-work",
            prepare=lambda library, _book: library.write_bytes(b"v1"),
            upgrader=lambda _library, _book: {"preserved": True},
            runner=silent,
            offline_mode="proxy",
            system="linux",
            check_probe=True,
        )
    planned = json.loads(_capture(main, ["plan", "--channel", "windows-msi-msix"])[1])
    assert planned["windows-msi-msix"][0]["alternate"][0] == "Add-AppxPackage"


@pytest.mark.parametrize("final", [False, True])
def test_snapshot_syncs_the_directory_on_posix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, final: bool
):
    opened: list[str] = []
    real_open = os.open

    def spy(path: str | os.PathLike[str], flags: int, *args: object, **kwargs: object) -> int:
        opened.append(os.fspath(path))
        return real_open(path, flags, *args, **kwargs)

    monkeypatch.setattr(os, "open", spy)
    trace = tmp_path / "trace.jsonl"
    checkpoint = tmp_path / "trace.jsonl.checkpoint"
    trace.write_bytes(b"{}\n")
    write_snapshot(trace, checkpoint, final)
    assert checkpoint.read_bytes() == trace.read_bytes()
    assert opened == ([os.fspath(tmp_path)] if os.name == "posix" else [])


@pytest.mark.parametrize(
    "seeder",
    [
        "rust",
        pytest.param(
            "python",
            marks=pytest.mark.skipif(
                os.name != "posix",
                reason="The Windows catalog cannot resolve the Python seeder's Unix path key",
            ),
        ),
    ],
)
def test_seed_upgrades_through_the_catalog(tmp_path: Path, seeder: str):
    book = tmp_path / "café.cbz"
    book.write_bytes(b"cbz")
    library = tmp_path / seeder / "library.sqlite"
    if seeder == "python":
        seed_v1(library, book, SQL)
    else:
        run_rust_seed(library, book, root=ROOT)
    report = run_rust_upgrade(library, book, root=ROOT)
    assert report["preserved"] is True
    assert report["resolved_book"] == 1


def _job_level_ifs(text: str) -> list[str]:
    """`if:` keys that belong to a job, before that job's `steps:` block."""

    found = []
    in_job = False
    seen_steps = False
    for line in text.splitlines():
        if line.startswith("  ") and not line.startswith("    ") and line.endswith(":"):
            in_job = True
            seen_steps = False
            continue
        if not in_job:
            continue
        if line.startswith("    steps:"):
            seen_steps = True
            continue
        if not seen_steps and line.startswith("    if:"):
            found.append(line.strip())
    return found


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
