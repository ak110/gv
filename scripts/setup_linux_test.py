import os
import tomllib

from scripts import setup_linux


def test_xwin_env_round_trip() -> None:
    path = os.pathsep.join(["/tools", "/sdk dir"])
    output = f"""export PATH='{path}';
export CC_x86_64_pc_windows_msvc=clang-cl;
export LIB='one;two';
export CFLAGS="-I/foo -I/bar";
unset RUSTFLAGS;
"""
    variables, paths = setup_linux.parse_xwin_env(output, {"PATH": "/tools"})
    assert tomllib.loads(setup_linux.render_mise_config(variables, paths))["env"] == {
        "_": {"path": ["/sdk dir"]},
        "CC_x86_64_pc_windows_msvc": "clang-cl",
        "LIB": "one;two",
        "CFLAGS": "-I/foo -I/bar",
    }
