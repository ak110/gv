import pathlib
import subprocess
import sys

_CONFIG = ".mise.local.toml"
_RUNNER = "scripts/cargo_runner_linux.sh"


def main() -> None:
    worktree = pathlib.Path(sys.argv[1]).resolve()
    git_directory = subprocess.check_output(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=worktree,
        text=True,
        encoding="utf-8",
    ).removesuffix("\n")
    if sys.platform == "linux":
        copy_cross_build_config(pathlib.Path(git_directory).parent, worktree)
    for command in (
        ["mise", "trust"],
        ["mise", "exec", "--", "pnpm", "install", "--frozen-lockfile"],
    ):
        result = subprocess.run(command, cwd=worktree, check=False)
        if result.returncode != 0:
            sys.exit(result.returncode)


def copy_cross_build_config(
    main_worktree: pathlib.Path, worktree: pathlib.Path
) -> None:
    source = main_worktree / _CONFIG
    if not source.exists():
        sys.exit(
            f"クロスビルドの設定{source}がない。"
            f"{main_worktree}で`mise install && mise run setup-linux`を実行してから、同じ操作をやり直す。"
        )
    config = source.read_text(encoding="utf-8")
    (worktree / _CONFIG).write_text(
        config.replace(str(main_worktree / _RUNNER), str(worktree / _RUNNER)),
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
