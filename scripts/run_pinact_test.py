import os
import subprocess
from unittest import mock

import pytest

from scripts import run_pinact


@pytest.mark.parametrize("pinact_rc", [0, 3])
def test_passes_gh_token_only_to_pinact_subprocess(pinact_rc: int) -> None:
    with (
        mock.patch(
            "scripts.run_pinact.shutil.which",
            side_effect=["/usr/bin/gh", "/usr/bin/pinact"],
        ),
        mock.patch("scripts.run_pinact.subprocess.run") as run,
        mock.patch.dict(os.environ, {}, clear=True),
    ):
        run.side_effect = [
            subprocess.CompletedProcess(
                ["/usr/bin/gh", "auth", "token"], 0, "tok-123\n", ""
            ),
            subprocess.CompletedProcess(["/usr/bin/pinact"], pinact_rc),
        ]
        assert run_pinact.main() == pinact_rc
        assert "GITHUB_TOKEN" not in os.environ
        assert run.call_count == 2
        pinact_call = run.call_args_list[1]
        assert pinact_call.args == (
            ["/usr/bin/pinact", "run", "--update", "--min-age", "1"],
        )
        assert pinact_call.kwargs["env"]["GITHUB_TOKEN"] == "tok-123"
        assert pinact_call.kwargs["check"] is False


def test_stops_without_running_pinact_when_gh_is_missing(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with (
        mock.patch("scripts.run_pinact.shutil.which", return_value=None),
        mock.patch("scripts.run_pinact.subprocess.run") as run,
    ):
        assert run_pinact.main() == 1
        run.assert_not_called()
    assert "gh auth login" in capsys.readouterr().err


@pytest.mark.parametrize(
    ("returncode", "stdout"),
    [(1, ""), (0, "   \n")],
)
def test_stops_without_running_pinact_when_token_is_unavailable(
    returncode: int,
    stdout: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with (
        mock.patch("scripts.run_pinact.shutil.which", return_value="/usr/bin/gh"),
        mock.patch("scripts.run_pinact.subprocess.run") as run,
    ):
        run.return_value = subprocess.CompletedProcess(
            ["/usr/bin/gh", "auth", "token"], returncode, stdout, "not logged in\n"
        )
        assert run_pinact.main() == 1
        assert run.call_count == 1
    assert "gh auth login" in capsys.readouterr().err
