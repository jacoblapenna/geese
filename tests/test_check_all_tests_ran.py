"""scripts/check_all_tests_ran.py: the report check behind CI's "all tests ran" job."""

import importlib.util
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "check_all_tests_ran.py"
spec = importlib.util.spec_from_file_location("check_all_tests_ran", SCRIPT)
assert spec is not None and spec.loader is not None
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)


def case(classname: str, name: str, outcome: str = "") -> str:
    inner = f"<{outcome}/>" if outcome else ""
    return f'<testcase classname="{classname}" name="{name}">{inner}</testcase>'


def run(tmp_path: Path, files: list[str], reports: dict[str, list[str]]) -> list[str]:
    tests = tmp_path / "repo" / "tests"
    for file in files:
        (tests / file).parent.mkdir(parents=True, exist_ok=True)
        (tests / file).write_text("")
    out = tmp_path / "junit"
    out.mkdir()
    for name, cases in reports.items():
        (out / name).write_text(f"<testsuites><testsuite>{''.join(cases)}</testsuite></testsuites>")
    return checker.check(out, tests)


def test_every_test_passing_once_is_clean(tmp_path):
    reports = {"a.xml": [case("tests.test_a", "test_one")]}
    assert run(tmp_path, ["test_a.py"], reports) == []


def test_no_reports_is_a_problem(tmp_path):
    assert run(tmp_path, ["test_a.py"], {}) != []


def test_a_skip_in_one_job_is_covered_by_a_pass_in_another(tmp_path):
    reports = {
        "a.xml": [case("tests.test_a", "test_one", "skipped")],
        "b.xml": [case("tests.test_a", "test_one")],
    }
    assert run(tmp_path, ["test_a.py"], reports) == []


def test_a_test_skipped_everywhere_is_named(tmp_path):
    reports = {
        "a.xml": [case("tests.test_a", "test_one", "skipped"), case("tests.test_a", "test_two")],
        "b.xml": [case("tests.test_a", "test_one", "skipped")],
    }
    problems = run(tmp_path, ["test_a.py"], reports)
    assert len(problems) == 1 and "tests.test_a::test_one" in problems[0]


def test_a_failure_is_named(tmp_path):
    reports = {"a.xml": [case("tests.test_a", "test_one", "failure")]}
    assert "never passed" in run(tmp_path, ["test_a.py"], reports)[0]


def test_a_file_in_no_report_is_named(tmp_path):
    reports = {"a.xml": [case("tests.test_a", "test_one")]}
    problems = run(tmp_path, ["test_a.py", "sub/test_b.py"], reports)
    assert len(problems) == 1 and "sub/test_b.py" in problems[0]


def test_a_module_skipped_at_import_everywhere_is_named(tmp_path):
    reports = {"a.xml": [case("", "tests.test_a", "skipped")]}
    assert "skipped at import" in run(tmp_path, ["test_a.py"], reports)[0]


def test_a_test_class_counts_for_its_file(tmp_path):
    # a method's classname carries the class: tests.test_a.TestThings
    reports = {"a.xml": [case("tests.test_a.TestThings", "test_one")]}
    assert run(tmp_path, ["test_a.py"], reports) == []


def test_a_test_class_covers_a_module_skipped_at_import_elsewhere(tmp_path):
    reports = {
        "a.xml": [case("", "tests.test_a", "skipped")],
        "b.xml": [case("tests.test_a.TestThings", "test_one")],
    }
    assert run(tmp_path, ["test_a.py"], reports) == []
