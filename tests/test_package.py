"""The package installs, and it runs on the released FastATP."""

import tomllib
from importlib import metadata
from pathlib import Path

import fastatp

import geese

ROOT = Path(__file__).resolve().parent.parent


def test_version_is_the_one_in_pyproject():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    assert geese.__version__ == project["version"]


def test_fastatp_is_an_installed_release_not_a_checkout():
    # a path or editable install would let Geese lean on unreleased FastATP
    dist = metadata.distribution("fastatp")
    assert dist.read_text("direct_url.json") is None
    assert fastatp.__version__ == dist.version


def test_it_cannot_be_published_by_accident():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    assert "Private :: Do Not Upload" in project["classifiers"]
