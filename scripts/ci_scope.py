import argparse
import json
import os
import pathlib
import re
import subprocess
import sys

_DOCS_PATTERN = re.compile(r"^(docs/.+|(.+/)?[^/]+\.md)$")


def main() -> None:
    parser = argparse.ArgumentParser(
        description="基点のCIが成功し、文書だけの検査で済む時はdocs、それ以外はfullを標準出力へ書く。"
    )
    parser.add_argument(
        "--base",
        default="",
        help="比較の基点のコミット。空、全桁0、存在しない、HEADの祖先でない場合はfullとする。",
    )
    args = parser.parse_args()
    print(scope(pathlib.Path.cwd(), args.base))
    sys.exit(0)


def scope(repository: pathlib.Path, base: str) -> str:
    if run_git(repository, "merge-base", "--is-ancestor", base, "HEAD").returncode != 0:
        print(
            f"基点{base!r}をHEADの祖先と確かめられないため全体を検査する",
            file=sys.stderr,
        )
        return "full"
    diff = run_git(
        repository, "diff", "--name-only", "--no-renames", "-z", base, "HEAD"
    )
    if diff.returncode != 0:
        print(
            f"差分を取得できないため全体を検査する: {diff.stderr.strip()}",
            file=sys.stderr,
        )
        return "full"
    changed = [name for name in diff.stdout.split("\0") if name]
    tracked = run_git(
        repository, "ls-files", "-z", "--", "*.rs", "build.rs", "Cargo.toml"
    )
    if tracked.returncode != 0:
        return "full"
    rust_sources = [
        (repository / name).read_text(encoding="utf-8")
        for name in tracked.stdout.split("\0")
        if name
    ]
    if classify(changed, rust_sources) != "docs":
        return "full"
    if not base_ci_passed(repository, base):
        print(
            f"基点{base!r}のCIの成功を確認できないため全体を検査する", file=sys.stderr
        )
        return "full"
    return "docs"


def base_ci_passed(repository: pathlib.Path, base: str) -> bool:
    branch = os.environ.get("BASE_BRANCH")
    if not branch:
        return False
    try:
        runs = subprocess.check_output(
            [
                "gh",
                "run",
                "list",
                "--workflow=ci.yaml",
                "--event=push",
                f"--branch={branch}",
                f"--commit={base}",
                "--limit=1",
                "--json=status,conclusion",
            ],
            cwd=repository,
            encoding="utf-8",
            timeout=60,
        )
        return json.loads(runs) == [{"status": "completed", "conclusion": "success"}]
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        print(f"CIの照会に失敗した: {error}", file=sys.stderr)
        return False


def classify(changed: list[str], rust_sources: list[str]) -> str:
    if not changed or not all(_DOCS_PATTERN.match(name) for name in changed):
        return "full"
    basenames = {name.rsplit("/", 1)[-1].casefold() for name in changed}
    for source in rust_sources:
        folded = source.casefold()
        if any(basename in folded for basename in basenames):
            return "full"
    return "docs"


def run_git(repository: pathlib.Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repository), *args],
        capture_output=True,
        encoding="utf-8",
        check=False,
        timeout=60,
    )


if __name__ == "__main__":
    main()
