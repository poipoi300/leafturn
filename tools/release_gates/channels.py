"""Official package channels and the five steps each release gate runs."""

from dataclasses import dataclass

from tools.release_gates import GateError


@dataclass(frozen=True)
class Step:
    """One packaged-install step.

    `alternate` is the other package tool when one channel covers two formats,
    such as MSI and MSIX. It is empty for the other channels.
    """

    name: str
    summary: str
    commands: tuple[str, ...]
    alternate: tuple[str, ...] = ()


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
    alternate_install: tuple[str, ...] = ()
    alternate_activation: tuple[str, ...] = ()
    alternate_offline: tuple[str, ...] = ()
    alternate_upgrade: tuple[str, ...] = ()
    alternate_uninstall: tuple[str, ...] = ()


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
        upgrade=("install", "-D", "-m", "0755", "{artifact}", "{installed}"),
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
        activation_check=(
            "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
            "-f",
            "{app}",
        ),
        offline_command=("open", "--env", "ALL_PROXY=http://127.0.0.1:9", "{app}"),
        upgrade=("ditto", "{app}", "/Applications/Leafturn.app"),
        uninstall=("rm", "-rf", "/Applications/Leafturn.app"),
    ),
    Channel(
        id="windows-msi-msix",
        title="Windows MSI/MSIX",
        system="windows",
        package="msi-msix",
        activation="MSI per-user CBZ Open With entry or AppX manifest handler",
        offline="a network-disabled Windows test session",
        install=("msiexec", "/i", "{artifact}", "/qn"),
        activation_check=(
            "reg",
            "query",
            r"HKCU\Software\Classes\.cbz\OpenWithProgids",
            "/v",
            "Leafturn.Archive.CBZ",
        ),
        offline_command=("{installed}", "--", "{book}"),
        upgrade=("msiexec", "/i", "{newer-artifact}", "/qn"),
        uninstall=("msiexec", "/x", "{product}", "/qn"),
        alternate_install=("Add-AppxPackage", "-Path", "{artifact}"),
        alternate_activation=("Get-AppxPackage", "-Name", "Leafturn"),
        alternate_offline=("Leafturn.exe", "--", "{book}"),
        alternate_upgrade=("Add-AppxPackage", "-Path", "{artifact}"),
        alternate_uninstall=("Remove-AppxPackage", "{package}"),
    ),
    Channel(
        id="windows-portable-zip",
        title="Windows portable ZIP",
        system="windows",
        package="zip",
        activation="explicit launch with the portable profile beside the executable",
        offline="a network-disabled Windows test session",
        install=("Expand-Archive", "-Path", "{artifact}", "-DestinationPath", "{prefix}"),
        activation_check=("{prefix}\\lt-app.exe", "--portable", "--", "{book}"),
        offline_command=("{prefix}\\lt-app.exe", "--portable", "--", "{book}"),
        upgrade=("Expand-Archive", "-Path", "{newer-artifact}", "-DestinationPath", "{prefix}", "-Force"),
        uninstall=("Remove-Item", "-LiteralPath", "{bundled-files}"),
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
        Step("cold_install", f"Cold install of {channel.title}", channel.install, channel.alternate_install),
        Step(
            "file_manager_activation",
            channel.activation,
            channel.activation_check,
            channel.alternate_activation,
        ),
        Step(
            "offline_open",
            f"Open offline via {channel.offline}",
            channel.offline_command,
            channel.alternate_offline,
        ),
        Step("upgrade_library", library, channel.upgrade, channel.alternate_upgrade),
        Step(
            "clean_uninstall",
            f"Remove {channel.package} binaries and handlers",
            channel.uninstall,
            channel.alternate_uninstall,
        ),
    )


def plan_all() -> dict[str, tuple[Step, ...]]:
    """Plan every official channel."""

    return {channel_id: plan(channel_id) for channel_id in channel_ids()}
