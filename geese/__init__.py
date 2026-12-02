"""Geese: a personal executive assistant you host yourself, built on FastATP."""

from importlib import metadata as _metadata

try:
    __version__ = _metadata.version("geese")  # pyproject.toml is the single source
except _metadata.PackageNotFoundError:  # pragma: no cover - source tree without an install
    __version__ = "0.0.0"

__all__ = ["__version__"]
