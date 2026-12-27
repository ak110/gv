---
name: update-recovery
user-invocable: false
description: 自己更新の実行ファイルの退避・置換・復元・付属ファイル配置とロールバックを有界に試験する。自己更新の処理を変えた時に起動する。
verifies:
  - src/updater.rs
  - src/updater/exhaustive.rs
verified-digest: f1b6ba5b545268436628fce1437b6fa64b9623376d69f6cc84e4045b351392dd
---

# 自己更新の復旧可能性

`src/updater.rs`の`execute_update_with_ops`を`src/updater/exhaustive.rs`の仮想ファイルシステム（`TraceOps`）上で1実行あたり最大2障害まで有界に探索する。
どの到達状態や途中強制終了後の再実行でも、配置済み新版か旧版を復旧に使えることを確かめる。
あわせて、必要な配置を終えるまで起動・成功終了に進まないことと、退避なしの単一障害ロールバックで新旧が混在しないことを試験する。

## 再実行

中断や障害の試験を見直すときは、モデルと実環境の保証範囲を区別するため、`.claude/skills/update-recovery/references/coverage.md`を読む。
実プロセス試験（`tests/self_update.rs`および`src/updater.rs`の起動試験）はウィンドウを起動するため、ユーザーのデスクトップでは実行せず一時ブランチのWindows CIで判定する。
Linuxではコンパイルまで行う。

```powershell
mise exec -- cargo test --locked --bin ぐらびゅ updater::
mise exec -- cargo test --locked --bin ぐらびゅ temp_cleanup::
mise exec -- cargo test --locked --test self_update
```

## 追従

配置前の完了と新旧混在を試験で検出できるか確かめるため、次の2つを一時的に入れてそれぞれ違反が出ることを確かめ、元へ戻す。

- `execute_update_with_ops`の付属ファイル失敗時のロールバックを外す（新旧混在の違反を検出する）
- `install_extra`の失敗を無視して続行させる（配置未完了での起動・成功終了の違反を検出する）

Windowsの実ファイルシステムと実プロセス更新の挙動は`src/updater.rs`および`tests/self_update.rs`の結合テストと比較する。

未検証の変更を検証済みと記録しないよう、試験を実行して結果を確認するまでは追従記録を保つ。
確認後に次のコマンドで更新する。

```shell
uvx --exclude-newer-package pyfltr2=false --from pyfltr2 pyfltr verification-sync --update .claude/skills/update-recovery/SKILL.md
```
