import subprocess


def main() -> None:
    hooks = subprocess.run(["git", "config", "--get", "core.hooksPath"], check=False)
    if hooks.returncode == 0:
        print(
            "core.hooksPathが設定済みのため、Gitの設定とフックは変更しません。"
            "コミット前にmise exec -- prek run --all-filesとmise run testを実行してください。"
        )
        return
    if hooks.returncode != 1:
        hooks.check_returncode()
    subprocess.run(
        ["mise", "exec", "--", "prek", "install", "-c", ".pre-commit-config.yaml"],
        check=True,
    )
    subprocess.run(
        ["git", "config", "--local", "commit.template", ".gitmessage"], check=True
    )


if __name__ == "__main__":
    main()
