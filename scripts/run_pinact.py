import os
import shutil
import subprocess
import sys


def main() -> int:
    gh = shutil.which("gh")
    if gh is None:
        print(
            "ghコマンドが見つからないため、pinactを実行できません。"
            "GitHub CLIをインストールし、gh auth loginでGitHubへログインしてから、"
            "mise run updateを再実行してください。",
            file=sys.stderr,
        )
        return 1

    token_result = subprocess.run(
        [gh, "auth", "token"],
        capture_output=True,
        text=True,
        check=False,
    )
    token = token_result.stdout.strip()
    if token_result.returncode != 0 or not token:
        print(
            "gh auth tokenでトークンを取得できないため、pinactを実行できません。"
            "gh auth loginでGitHubへログインしてから、mise run updateを再実行してください。",
            file=sys.stderr,
        )
        return 1

    pinact = shutil.which("pinact")
    if pinact is None:
        print(
            "pinactコマンドが見つからないため、GitHub Actionsを更新できません。"
            "mise installを実行してから、mise run updateを再実行してください。",
            file=sys.stderr,
        )
        return 1

    env = os.environ.copy()
    env["GITHUB_TOKEN"] = token
    result = subprocess.run(
        [pinact, "run", "--update", "--min-age", "1"],
        env=env,
        check=False,
    )
    return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
