"""Stage a portable build, open it offline, upgrade its library, and uninstall it."""

import os
import shutil
import stat
import subprocess
import sys
import zipfile
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path, PureWindowsPath

from tools.release_gates import GateError

LEAKED_ENV = (
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "NIRI_SOCKET",
    "PULSE_SERVER",
    "SWAYSOCK",
    "DBUS_SESSION_BUS_ADDRESS",
)
PROXY = "http://127.0.0.1:9"
PROXY_KEYS = ("http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY")
PROBE = (
    sys.executable,
    "-c",
    "import socket; socket.create_connection(('1.1.1.1', 443), 2)",
)


@dataclass(frozen=True)
class CommandResult:
    """Captured result of one gate command."""

    returncode: int
    stdout: str
    stderr: str


Runner = Callable[[list[str], Mapping[str, str]], CommandResult]


def isolated_env(home: Path, runtime: Path, base: Mapping[str, str] | None = None) -> dict[str, str]:
    """Environment for a headless launch that cannot see the user's session.

    On POSIX, `XDG_RUNTIME_DIR` is mode `0700`. Display, niri, Pulse and PipeWire point
    nowhere. The caller still has to avoid opening a window.
    """

    env = dict(os.environ if base is None else base)
    for name in LEAKED_ENV:
        env.pop(name, None)
    runtime.mkdir(parents=True, exist_ok=True)
    if os.name == "posix":
        runtime.chmod(0o700)
    home.mkdir(parents=True, exist_ok=True)
    env["XDG_RUNTIME_DIR"] = str(runtime)
    env["HOME"] = str(home)
    env["USERPROFILE"] = str(home)
    env["APPDATA"] = str(home)
    env["XDG_CONFIG_HOME"] = str(home / "config")
    env["XDG_DATA_HOME"] = str(home / "data")
    env["PIPEWIRE_REMOTE"] = str(runtime / "no-pipewire")
    return env


def apply_offline(mode: str, argv: list[str], env: dict[str, str]) -> tuple[list[str], dict[str, str]]:
    """Wrap a command so it has no usable network.

    `netns` uses a user network namespace. `proxy` points every proxy variable
    at a closed local port; it does not block raw sockets, so the namespace is
    preferred when `unshare` works.
    """

    if mode == "proxy":
        for key in PROXY_KEYS:
            env[key] = PROXY
        return argv, env
    if mode == "netns":
        return ["unshare", "--net", "--map-root-user", "--", *argv], env
    raise GateError(f"unknown offline mode {mode}")


def netns_available(runner: Callable[..., subprocess.CompletedProcess[str]] | None = None) -> bool:
    """Whether `unshare --net --map-root-user` can start a process."""

    run = subprocess.run if runner is None else runner
    try:
        result = run(
            ["unshare", "--net", "--map-root-user", "--", "true"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return result.returncode == 0


def select_offline_mode(probe: Callable[[], bool] | None = None) -> str:
    """Prefer a network namespace and fall back to proxy variables."""

    check = netns_available if probe is None else probe
    return "netns" if check() else "proxy"


def run_command(argv: list[str], env: Mapping[str, str], timeout: float = 60) -> CommandResult:
    """Run a command with a captured result and no inherited session variables beyond `env`."""

    completed = subprocess.run(
        argv,
        env=dict(env),
        capture_output=True,
        encoding="utf-8",
        timeout=timeout,
        check=False,
    )
    return CommandResult(completed.returncode, completed.stdout, completed.stderr)


def assert_offline(mode: str, env: Mapping[str, str], runner: Runner) -> None:
    """Fail when the selected offline mode is not actually in effect."""

    if mode == "proxy":
        missing = [key for key in PROXY_KEYS if env.get(key) != PROXY]
        if missing:
            raise GateError(f"proxy offline mode left {missing[0]} unset")
        return
    if mode != "netns":
        raise GateError(f"unknown offline mode {mode}")
    argv, probe_env = apply_offline("netns", list(PROBE), dict(env))
    result = runner(argv, probe_env)
    if result.returncode == 0:
        raise GateError("network namespace could still reach 1.1.1.1:443")


def desktop_exec(binary: Path) -> str:
    """Quote an Exec token so spaces stay one argument."""

    text = str(binary)
    if any(character in text for character in ' \t"\\'):
        escaped = text.replace("\\", "\\\\").replace('"', '\\"')
        return f'"{escaped}"'
    return text


def exec_token(exec_line: str) -> str:
    """The executable token of a desktop `Exec=` line, without field codes."""

    value = exec_line.removeprefix("Exec=").strip()
    if value.startswith('"'):
        token = []
        escaped = False
        for character in value[1:]:
            if escaped:
                token.append(character)
                escaped = False
                continue
            if character == "\\":
                escaped = True
                continue
            if character == '"':
                return "".join(token)
            token.append(character)
        return "".join(token)
    return value.split(" ", 1)[0]


def write_desktop(path: Path, binary: Path) -> None:
    """Write a file-manager entry that opens books with `binary`."""

    path.parent.mkdir(parents=True, exist_ok=True)
    mime = "application/vnd.comicbook+zip;application/vnd.comicbook-rar;application/zip;"
    path.write_text(
        "\n".join(
            [
                "[Desktop Entry]",
                "Type=Application",
                "Name=Leafturn",
                f"Exec={desktop_exec(binary)} %f",
                f"MimeType={mime}",
                "",
            ]
        ),
        encoding="utf-8",
    )


def require_desktop(path: Path, binary: Path) -> None:
    """Require a desktop entry whose Exec token is `binary` and whose MIME list is set."""

    text = path.read_text(encoding="utf-8")
    exec_line = next((line for line in text.splitlines() if line.startswith("Exec=")), "")
    mime_line = next((line for line in text.splitlines() if line.startswith("MimeType=")), "")
    mime = mime_line.removeprefix("MimeType=").strip().strip(";")
    if "Type=Application" not in text or exec_token(exec_line) != str(binary) or not mime:
        raise GateError(f"{path} does not activate {binary}")


def host_system(platform: str | None = None) -> str:
    """`linux`, `macos`, or `windows` for the machine running the gate."""

    name = sys.platform if platform is None else platform
    if name == "darwin":
        return "macos"
    if name == "win32":
        return "windows"
    return "linux"


def write_activation(prefix: Path, binary: Path, system: str) -> Path:
    """Write the file-manager handler for `system` under `prefix`."""

    if system == "windows":
        path = prefix / "Leafturn.Book.progid"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'@="{binary}" "%1"\n', encoding="utf-8")
        return path
    if system == "macos":
        path = prefix / "Leafturn.app" / "Contents" / "Info.plist"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            "\n".join(
                [
                    '<?xml version="1.0" encoding="UTF-8"?>',
                    '<plist version="1.0"><dict>',
                    "<key>CFBundleIdentifier</key><string>app.leafturn</string>",
                    f"<key>CFBundleExecutable</key><string>{binary}</string>",
                    "</dict></plist>",
                    "",
                ]
            ),
            encoding="utf-8",
        )
        return path
    if system != "linux":
        raise GateError(f"unknown activation system {system}")
    path = prefix / "share" / "applications" / "leafturn.desktop"
    write_desktop(path, binary)
    return path


def require_activation(path: Path, binary: Path, system: str) -> None:
    """Fail when the handler for `system` does not name `binary`."""

    if system == "linux":
        require_desktop(path, binary)
        return
    text = path.read_text(encoding="utf-8")
    if str(binary) not in text:
        raise GateError(f"{path} does not activate {binary}")


def _reject_member(info: zipfile.ZipInfo) -> None:
    # filename is already cut at a NUL and, on Windows, has its backslashes replaced.
    name = info.orig_filename
    # Windows rules also cover every absolute POSIX path.
    path = PureWindowsPath(name)
    mode = info.external_attr >> 16
    if (
        "\\" in name
        or "\0" in name
        or path.anchor
        or ".." in path.parts
        or stat.S_ISLNK(mode)
    ):
        raise GateError(f"portable archive member escapes the prefix: {name}")


def build_portable_zip(binary: Path, archive: Path) -> None:
    """Zip `binary` as `lt-app` or `lt-app.exe` inside a portable layout."""

    if binary.name not in {"lt-app", "lt-app.exe"}:
        raise GateError(f"portable binary must be named lt-app or lt-app.exe, got {binary.name}")
    archive.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive, "w") as zipped:
        zipped.write(binary, binary.name)


def extract_portable_zip(archive: Path, prefix: Path) -> Path:
    """Extract a portable zip. Members that leave `prefix` are refused.

    Files already in `prefix` and absent from the archive, including
    `library.sqlite`, are left in place so an upgrade can replace the binary.
    """

    prefix.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive) as zipped:
        for info in zipped.infolist():
            _reject_member(info)
        zipped.extractall(prefix)
    binary = next((prefix / name for name in ("lt-app", "lt-app.exe") if (prefix / name).is_file()), None)
    if binary is None:
        raise GateError(f"{archive} did not contain lt-app")
    binary.chmod(binary.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return binary


def unexpected_leftovers(prefix: Path) -> list[Path]:
    """Files and links still under `prefix`."""

    if not prefix.exists():
        return []
    return sorted(path for path in prefix.rglob("*") if path.is_file() or path.is_symlink())


def uninstall_prefix(prefix: Path) -> list[Path]:
    """Remove `prefix` and fail if a binary, desktop file or other file remains."""

    if prefix.exists():
        shutil.rmtree(prefix)
    left = unexpected_leftovers(prefix)
    if left:
        raise GateError(f"uninstall left {len(left)} file(s): {left[0]}")
    return left


def rust_seed_command(library: Path, book: Path) -> list[str]:
    """xtask command that writes a version-1 library with the catalog path key."""

    return [
        "cargo",
        "run",
        "--quiet",
        "--locked",
        "-p",
        "xtask",
        "--",
        "gates",
        "seed",
        "--library",
        str(library),
        "--book",
        str(book),
    ]


def run_rust_seed(
    library: Path,
    book: Path,
    runner: Callable[[list[str]], CommandResult] | None = None,
    *,
    root: Path | None = None,
) -> None:
    """Seed `library` through `xtask gates seed`.

    `root` is the workspace `cargo` runs in. The Rust seeder matches
    `serde_json` of the book `OsStr` on Linux, macOS, and Windows, so the
    Python seeder is not used when the upgrader is `xtask`.
    """

    def cargo(argv: list[str]) -> CommandResult:
        return _cargo_runner(argv, root)

    run = runner if runner is not None else cargo
    result = run(rust_seed_command(library, book))
    if result.returncode != 0:
        raise GateError(result.stderr.strip() or "xtask gates seed failed")


def rust_upgrade_command(library: Path, book: Path) -> list[str]:
    """xtask command that migrates `library` with the shipping catalog."""

    return [
        "cargo",
        "run",
        "--quiet",
        "--locked",
        "-p",
        "xtask",
        "--",
        "gates",
        "upgrade",
        "--library",
        str(library),
        "--book",
        str(book),
    ]


def run_rust_upgrade(
    library: Path,
    book: Path,
    runner: Callable[[list[str]], CommandResult] | None = None,
    *,
    root: Path | None = None,
) -> dict[str, object]:
    """Run the catalog upgrade and parse its JSON report.

    `root` is the workspace `cargo` runs in, so `--root` is not ignored.
    """

    import json

    def cargo(argv: list[str]) -> CommandResult:
        return _cargo_runner(argv, root)

    run = runner if runner is not None else cargo
    result = run(rust_upgrade_command(library, book))
    if result.returncode != 0:
        raise GateError(result.stderr.strip() or "xtask gates upgrade failed")
    try:
        report = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise GateError(f"xtask upgrade did not print JSON: {result.stdout!r}") from error
    if not isinstance(report, dict) or not report.get("preserved"):
        raise GateError(f"catalog upgrade did not preserve membership: {report}")
    return report


def _cargo_runner(argv: list[str], root: Path | None = None) -> CommandResult:
    completed = subprocess.run(argv, cwd=root, capture_output=True, encoding="utf-8", check=False)
    return CommandResult(completed.returncode, completed.stdout, completed.stderr)


def verify_portable(
    *,
    binary: Path,
    prefix: Path,
    work: Path,
    prepare: Callable[[Path, Path], None],
    upgrader: Callable[[Path, Path], Mapping[str, object]],
    runner: Runner | None = None,
    offline_mode: str | None = None,
    system: str | None = None,
    check_probe: bool = False,
) -> dict[str, object]:
    """Install a portable zip, activate it, open it offline, upgrade, and remove it.

    `prepare` writes the existing version-1 library. The zip is extracted a
    second time, which replaces the binary and must not rewrite that file.
    `upgrader` then migrates it and returns a mapping with `preserved` true.
    The prefix is removed even when a later step fails.
    """

    run = run_command if runner is None else runner
    mode = select_offline_mode() if offline_mode is None else offline_mode
    host = host_system() if system is None else system
    work.mkdir(parents=True, exist_ok=True)
    home = work / "home"
    runtime = work / "runtime"
    archive = work / "leafturn.zip"
    library = prefix / "library.sqlite"
    book = work / "book.cbz"
    book.write_bytes(b"cbz")
    report: dict[str, object] = {"offline": mode, "system": host}
    try:
        build_portable_zip(binary, archive)
        staged = extract_portable_zip(archive, prefix)
        activation = write_activation(prefix, staged, host)
        require_activation(activation, staged, host)
        prepare(library, book)
        env = isolated_env(home, runtime)
        argv, env = apply_offline(mode, [str(staged), "--help"], env)
        assert_offline(mode, env, run)
        opened = run(argv, env)
        report["help_code"] = opened.returncode
        if opened.returncode != 0:
            raise GateError(f"offline open failed: {opened.stderr}")
        if check_probe:
            probe_argv, probe_env = apply_offline(
                mode,
                [str(staged), "--probe", "nope", "--probe-out", str(work / "probe.jsonl"), str(book)],
                dict(env),
            )
            probed = run(probe_argv, probe_env)
            report["probe_code"] = probed.returncode
            probe_text = probed.stderr + probed.stdout
            if "unknown reader scenario" not in probe_text:
                raise GateError(f"probe parser did not reject an unknown scenario: {probe_text}")
            report["probe_parser"] = True
        payload = library.read_bytes()
        extract_portable_zip(archive, prefix)
        if library.read_bytes() != payload:
            raise GateError("upgrade rewrote library.sqlite")
        require_activation(activation, prefix / staged.name, host)
        upgraded = upgrader(library, book)
        report["upgrade"] = dict(upgraded)
        if not upgraded.get("preserved"):
            raise GateError(f"upgrade did not preserve the library: {upgraded}")
        left = uninstall_prefix(prefix)
        report["leftovers"] = [str(path) for path in left]
    finally:
        if prefix.exists():
            shutil.rmtree(prefix, ignore_errors=True)
    return report
