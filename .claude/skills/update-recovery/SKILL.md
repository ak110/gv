---
name: update-recovery
user-invocable: false
description: 自己更新の実行ファイルの退避・置換・復元・付属ファイル配置とロールバックを有界に試験する。自己更新の処理を変えた時に起動する。
verifies:
  - src/updater.rs
  - src/updater/exhaustive.rs
verified-digest: 15ba7776472264df4efc70dcb62f286ee10ba5f643f407ac26a5f12690207443
---

# 自己更新の復旧可能性

`src/updater.rs`の`execute_update_with_ops`を`src/updater/exhaustive.rs`の仮想ファイルシステム（`TraceOps`）上で全分岐探索する。
どの到達状態や途中強制終了後の再実行でも、配置済み新版か旧版を復旧に使えることを確かめる。
あわせて、必要な配置を終えるまで起動・成功終了に進まないことと、付属ファイル配置失敗時のロールバックで新旧が混在しないことを試験する。

## 再実行

中断や障害の試験を見直すときは、モデルと実環境の保証範囲を区別するため、`.claude/skills/update-recovery/references/coverage.md`を読む。
Windowsで次を実行する。
Linuxではコンパイルまで行い、合否はWindows CIで判定する。

```powershell
mise exec -- cargo test --locked updater::
```

## 追従

配置前の完了や新旧混在を試験で検出できるか確かめるため、`execute_update_with_ops`の付属ファイル失敗時のロールバックを一時的に外し、失敗と復元後の結果を比べる。
Windowsの実ファイルシステムとプロセス終了待ちの挙動は`src/updater.rs`の結合テストと比較する。

未検証の変更を検証済みと記録しないよう、試験を実行して結果を確認するまでは追従記録を保つ。
確認後に次のコマンドで更新する。

```shell
uvx --exclude-newer-package pyfltr2=false --from pyfltr2 pyfltr verification-sync --update .claude/skills/update-recovery/SKILL.md
```
