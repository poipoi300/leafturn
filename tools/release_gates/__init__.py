"""Packaged-install, soak, and GPUI Kit canary release gates."""

__all__ = ["GateError"]


class GateError(Exception):
    """A release gate could not run or did not pass."""
