import os
import pathlib
import subprocess
import tomllib
import typing

import pytest

from scripts import setup_linux

_XWIN_ENV = """export PATH='/tools:/sdk dir';
export CC_x86_64_pc_windows_msvc=clang-cl;
export CFLAGS_x86_64_pc_windows_msvc="-I/foo -I/bar";
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link;
export TARGET_CC=clang-cl;
export TARGET_CXX=clang-cl;
export TARGET_AR=llvm-ar;
export CL_FLAGS="-I/foo";
export RCFLAGS="-I/foo";
export LIB='one;two';
export CMAKE_SYSTEM_NAME=Windows;
export RUSTFLAGS="";
"""


def test_xwin_env_keeps_only_target_scoped_variables() -> None:
    output = _XWIN_ENV.replace(
        "/tools:/sdk dir", os.pathsep.join(["/tools", "/sdk dir"])
    )
    variables, paths = setup_linux.parse_xwin_env(output, {"PATH": "/tools"})
    assert tomllib.loads(setup_linux.render_mise_config(variables, paths))["env"] == {
        "_": {"path": ["/sdk dir"]},
        "CC_x86_64_pc_windows_msvc": "clang-cl",
        "CFLAGS_x86_64_pc_windows_msvc": "-I/foo -I/bar",
        "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER": "lld-link",
    }


@pytest.mark.parametrize(
    ("dpkg_output", "uses_sudo"),
    [
        ("installed\ninstalled\ninstalled\n", False),
        ("installed\ninstalled\n", True),
        ("installed\nconfig-files\ninstalled\n", True),
    ],
)
def test_sudo_only_when_packages_are_missing(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
    dpkg_output: str,
    uses_sudo: bool,
) -> None:
    commands: list[str] = []

    def run(
        command: list[str], **_kwargs: typing.Any
    ) -> subprocess.CompletedProcess[str]:
        commands.append(command[0])
        stdout = {"dpkg-query": dpkg_output, "cargo": _XWIN_ENV}.get(command[0], "")
        return subprocess.CompletedProcess(command, 0, stdout=stdout)

    output = tmp_path / ".mise.local.toml"
    monkeypatch.setattr(setup_linux, "_OUTPUT", output)
    monkeypatch.setattr(subprocess, "run", run)

    setup_linux.main()

    assert ("sudo" in commands) == uses_sudo
    env = tomllib.loads(output.read_text(encoding="utf-8"))["env"]
    assert env["CARGO_BUILD_TARGET"] == "x86_64-pc-windows-msvc"
