"""The logo files in brand/ are the ones brand/make.py draws."""

import importlib.util
import xml.etree.ElementTree as ET
from pathlib import Path

import pytest

BRAND = Path(__file__).resolve().parent.parent / "brand"


def _make():
    spec = importlib.util.spec_from_file_location("brand_make", BRAND / "make.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FILES = _make().files()


def test_the_script_draws_every_svg_in_the_folder():
    assert set(FILES) == {p.name for p in BRAND.glob("*.svg")}


@pytest.mark.parametrize("name", sorted(FILES))
def test_file_is_up_to_date(name):
    # a stale file means make.py changed without `python brand/make.py --write`
    assert (BRAND / name).read_text() == FILES[name]


@pytest.mark.parametrize("name", sorted(FILES))
def test_file_is_well_formed_svg(name):
    root = ET.fromstring(FILES[name])
    assert root.tag == "{http://www.w3.org/2000/svg}svg"
    assert root.get("viewBox")


def test_nothing_to_write():
    assert _make().main(write=False) == 0
