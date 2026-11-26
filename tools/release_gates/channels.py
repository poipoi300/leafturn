"""Official package channels and the five steps each release gate runs."""

from dataclasses import dataclass

from tools.release_gates import GateError


@dataclass(frozen=True)
class Step:
    """One packaged-install step."""

    name: str
    summary: str
    commands: tuple[str, ...]


@dataclass(frozen=True)
class Channel:
    """A shippable Leafturn package and the commands that install it."""

    id: str
    title: str
    system: str
    package: str
    activation: str
    offline: str
    install: tuple[str, ...]
    activation_check: tuple[str, ...]
    offline_command: tuple[str, ...]
    upgrade: tuple[str, ...]
    uninstall: tuple[str, ...]


_CHANNELS = (
    Channel(
        id="linux-flatpak",
        title="Linux Flatpak",
        system="linux",
        package="flatpak",
        activation="exported .desktop file with MimeType",
        offline="flatpak run --unshare=network",
        install=("flatpak", "install", "--user", "--noninteractive", "{artifact}"),
        activation_check=("flatpak", "info", "--show-metadata", "{ref}"),
        offline_command=("flatpak", "run", "--unshare=network", "{ref}", "--help"),
        upgrade=("flatpak", "update", "--user", "--noninteractive", "{ref}"),
        uninstall=("flatpak", "uninstall", "--user", "--noninteractive", "{ref}"),
    ),
    Channel(
        id="linux-appimage",
        title="Linux AppImage",
        system="linux",
        package="appimage",
        activation="bundled .desktop file with MimeType",
        offline="unshare --net",
        install=("chmod", "+x", "{artifact}"),
        activation_check=("{artifact}", "--appimage-extract", "*.desktop"),
        offline_command=("unshare", "--net", "--map-root-user", "--", "{artifact}", "--help"),
        upgrade=("install", "--replace", "{artifact}"),
        uninstall=("rm", "-f", "{artifact}", "{desktop}"),
    ),
    Channel(
        id="macos-dmg",
        title="macOS DMG",
        system="macos",
        package="dmg",
        activation="Launch Services UTI handler for the .app",
        offline="proxy-disabled launch",
        install=("hdiutil", "attach", "{artifact}"),
        activation_check=("lsregister", "-dump", "{app}"),
        offline_command=("open", "--env", "ALL_PROXY=http://127.0.0.1:9", "{app}"),
        upgrade=("ditto", "{app}", "/Applications/Leafturn.app"),
        uninstall=("rm", "-rf", "/Applications/Leafturn.app"),
    ),
    Channel(
        id="windows-msi-msix",
        title="Windows MSI/MSIX",
        system="windows",
        package="msi-msix",
        activation="ProgID and AppX manifest handler",
        offline="proxy-disabled launch",
        install=("msiexec", "/i", "{artifact}", "/qn"),
        activation_check=("Get-AppxPackage", "Leafturn"),
        offline_command=("Leafturn.exe",),
        upgrade=("msiexec", "/i", "{artifact}", "REINSTALL=ALL", "/qn"),
        uninstall=("msiexec", "/x", "{product}", "/qn"),
    ),
    Channel(
        id="windows-portable-zip",
        title="Windows portable ZIP",
        system="windows",
        package="zip",
        activation="per-user ProgID written beside the prefix",
        offline="proxy-disabled or network namespace",
        install=("Expand-Archive", "-Path", "{artifact}", "-DestinationPath", "{prefix}"),
        activation_check=("Get-Item", "{prefix}\\share\\leafturn.desktop"),
        offline_command=("{prefix}\\lt-app.exe", "--help"),
        upgrade=("Expand-Archive", "-Path", "{artifact}", "-DestinationPath", "{prefix}", "-Force"),
        uninstall=("Remove-Item", "-Recurse", "-Force", "{prefix}"),
    ),
)

CHANNELS = {channel.id: channel for channel in _CHANNELS}
STEP_NAMES = (
    "cold_install",
    "file_manager_activation",
    "offline_open",
    "upgrade_library",
    "clean_uninstall",
)


def channel_ids() -> tuple[str, ...]:
    """Stable ids for the five official channels."""

    return tuple(CHANNELS)


def plan(channel_id: str) -> tuple[Step, ...]:
    """Return the cold-install, activation, offline, upgrade and uninstall steps."""

    try:
        channel = CHANNELS[channel_id]
    except KeyError as error:
        known = ", ".join(CHANNELS)
        raise GateError(f"unknown channel {channel_id}; expected one of {known}") from error
    library = "keep the existing SQLite library (bookmarks and history)"
    return (
        Step("cold_install", f"Cold install of {channel.title}", channel.install),
        Step("file_manager_activation", channel.activation, channel.activation_check),
        Step("offline_open", f"Open offline via {channel.offline}", channel.offline_command),
        Step("upgrade_library", library, channel.upgrade),
        Step("clean_uninstall", f"Remove {channel.package} binaries and handlers", channel.uninstall),
    )


def plan_all() -> dict[str, tuple[Step, ...]]:
    """Plan every official channel."""

    return {channel_id: plan(channel_id) for channel_id in channel_ids()}
