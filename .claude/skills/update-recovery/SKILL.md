---
name: update-recovery
user-invocable: false
description: 生成された自己更新用バッチの実行ファイルの退避・置換・復元・付属ファイル配置を有界に試験する。自己更新の処理を変えた時に起動する。
verifies:
  - src/updater.rs
  - src/updater/exhaustive.rs
verified-digest: 9a5de68eaab477caa41f2200c890b1fbf243bd4003e444a402b1639f5ab371dd
---

# 自己更新の復旧可能性

`src/updater.rs`の`build_update_batch_bytes`が生成したバッチを`src/updater/exhaustive.rs`で台本として読み、配置済み新版か旧版を復旧に使えること、必要な配置を終えるまで完了・起動・成功終了に進まないことを試験する。
新しい命令を追加した場合は、対応するファイル操作と分岐を試験側に反映する。
復旧できない場合も合格するのを防ぐため、未対応の命令があれば試験を失敗させ、対応後に再実行する。

## 再実行

中断や障害の試験を見直すときは、モデルと実環境の保証範囲を区別するため、`.claude/skills/update-recovery/references/coverage.md`を読む。
Windowsで次を実行する。
Linuxではコンパイルまで行い、合否はWindows CIで判定する。

```powershell
mise exec -- cargo test --locked updater::exhaustive::
```

## 追従

配置前の完了を試験で検出できるか確かめるため、付属ファイルのコピー失敗時の分岐を生成コードから一時的に外し、失敗と復元後の結果を比べる。
Win32や`cmd.exe`の実挙動は`src/updater.rs`の結合テストと比較する。

未検証の変更を検証済みと記録しないよう、試験を実行して結果を確認するまでは追従記録を保つ。
確認後に次のコマンドで更新する。

```shell
uvx --exclude-newer-package pyfltr2=false --from pyfltr2 pyfltr verification-sync --update .claude/skills/update-recovery/SKILL.md
```
