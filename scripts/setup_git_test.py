import subprocess
from unittest import mock

import pytest

from scripts import setup_git


def test_external_hooks_leave_git_settings_untouched() -> None:
    with mock.patch("scripts.setup_git.subprocess.run") as run:
        run.return_value.returncode = 0
        setup_git.main()
        run.assert_called_once_with(
            ["git", "config", "--get", "core.hooksPath"], check=False
        )


def test_hook_install_failure_stops_setup() -> None:
    with mock.patch("scripts.setup_git.subprocess.run") as run:
        run.side_effect = [
            subprocess.CompletedProcess(["git"], 1),
            subprocess.CalledProcessError(2, ["prek"]),
        ]
        with pytest.raises(subprocess.CalledProcessError):
            setup_git.main()
        run.assert_called_with(
            ["mise", "exec", "--", "prek", "install", "-c", ".pre-commit-config.yaml"],
            check=True,
        )
