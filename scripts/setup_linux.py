import json
import os
import pathlib
import re
import shlex
import subprocess
import sys
import tomllib

_TARGET = "x86_64-pc-windows-msvc"
_TARGET_ENV = _TARGET.upper().replace("-", "_")
_ROOT = pathlib.Path(__file__).resolve().parent.parent
_OUTPUT = _ROOT / ".mise.local.toml"
_RUNNER = _ROOT / "scripts" / "cargo_runner_linux.sh"
_EXPORT_PATTERN = re.compile(r"^export ([A-Za-z_][A-Za-z0-9_]*)=(.*);$")

_PACKAGES = ["clang", "lld", "llvm"]


def main() -> None:
    env = _clean_env()
    if not _packages_installed(env):
        _run(["sudo", "apt-get", "install", "-y", *_PACKAGES], env)
    _run(["rustup", "target", "add", _TARGET], env)
    _run(["cargo", "install", "--locked", "cargo-xwin"], env)
    env_output = _run(["cargo", "xwin", "env", "--target", _TARGET], env, capture=True)
    variables, paths = parse_xwin_env(env_output, env)
    variables["CARGO_BUILD_TARGET"] = _TARGET
    rustflags_key = f"CARGO_TARGET_{_TARGET_ENV}_RUSTFLAGS"
    variables[rustflags_key] = (
        f"{variables.get(rustflags_key, '')} --cfg gv_no_rar".strip()
    )
    variables[f"CARGO_TARGET_{_TARGET_ENV}_RUNNER"] = str(_RUNNER)
    _OUTPUT.write_text(render_mise_config(variables, paths), encoding="utf-8")
    print(f"{_OUTPUT}へ保存した")


def _clean_env() -> dict[str, str]:
    """前回生成した`.mise.local.toml`の値を除いた環境を返す。

    再実行ではmiseが前回の`.mise.local.toml`を環境へ読み込んでいる。
    そのままでは`CARGO_BUILD_TARGET`によりホスト向けの`cargo install`までWindowsターゲットになり、
    `cargo xwin env`も既存の`LIB`・`PATH`へ同じ値を重ねて出力するため、前回の値を外して初回と同じ環境にする。
    """
    env = dict(os.environ)
    env.pop("CARGO_BUILD_TARGET", None)
    if not _OUTPUT.exists():
        return env
    previous = tomllib.loads(_OUTPUT.read_text(encoding="utf-8")).get("env", {})
    for name in previous:
        if name != "_":
            env.pop(name, None)
    previous_paths = previous.get("_", {}).get("path", [])
    env["PATH"] = os.pathsep.join(
        p for p in env.get("PATH", "").split(os.pathsep) if p not in previous_paths
    )
    return env


def _packages_installed(env: dict[str, str]) -> bool:
    result = subprocess.run(
        ["dpkg-query", "-W", "-f=${db:Status-Status}\n", *_PACKAGES],
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    return result.stdout.split() == ["installed"] * len(_PACKAGES)


def _run(command: list[str], env: dict[str, str], capture: bool = False) -> str:
    print("+ " + " ".join(command), flush=True)
    result = subprocess.run(
        command,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE if capture else None,
    )
    if result.returncode != 0:
        print(
            f"コマンドが終了コード{result.returncode}で失敗した: {' '.join(command)}\n"
            "直前の出力で原因を確認して解消し、`mise run setup-linux`を再実行する。",
            file=sys.stderr,
        )
        sys.exit(result.returncode)
    return result.stdout if capture else ""


def parse_xwin_env(
    output: str, env: dict[str, str]
) -> tuple[dict[str, str], list[str]]:
    current_path = env.get("PATH", "").split(os.pathsep)
    variables: dict[str, str] = {}
    paths: list[str] = []
    for line in output.splitlines():
        match = _EXPORT_PATTERN.match(line.strip())
        if match is None:
            continue
        name, raw_value = match.groups()
        (value,) = shlex.split(raw_value)
        if name == "PATH":
            paths = [p for p in value.split(os.pathsep) if p and p not in current_path]
        elif _TARGET_ENV in name.upper():
            # 名前にターゲットを含まない変数（`TARGET_CC`・`LIB`など）は、ホスト向けのビルドにも作用するため保存しない。 (pyfltr: allow-comment)
            variables[name] = value
    if not variables:
        print(
            "cargo xwin envの出力から`export 名前=値;`形式の環境変数を読み取れない。\n"
            f"`cargo xwin env --target {_TARGET}`を単独で実行して出力形式を確認する。"
            "cargo-xwinのバージョンによって出力形式が異なる場合は、`scripts/setup_linux.py`の読み取りを出力形式へ合わせてから"
            "`mise run setup-linux`を再実行する。",
            file=sys.stderr,
        )
        sys.exit(1)
    return variables, paths


def render_mise_config(variables: dict[str, str], paths: list[str]) -> str:
    lines = [
        "# scripts/setup_linux.py が生成するLinuxクロスビルド用の設定（Git管理外）。",
        "# 再生成は`mise run setup-linux`で行う。",
        "[env]",
    ]
    if paths:
        lines.append(f"_.path = [{', '.join(json.dumps(p) for p in paths)}]")
    lines.extend(
        f"{name} = {json.dumps(value)}" for name, value in sorted(variables.items())
    )
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    main()
