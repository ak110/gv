---
name: image-transform-boundaries
user-invocable: false
description: 画像の範囲抽出・反転・回転・拡縮の画素と寸法を、小さな入力の全列挙と固定幅整数の境界で確かめる。対象コードの変更後に起動する。
verifies:
  - src/filter/transform.rs
  - src/filter/transform/exhaustive.rs
  - src/selection.rs
  - src/image/standard.rs
verified-digest: 9113914d03b9abe134da8874328c3416c9acc2a3f2013312b12fbb95f84f2e5c
---

# 画像の幾何変換の境界

保存画像の端の欠落や寸法計算の誤りを検出するため、`src/filter/transform/exhaustive.rs`から`src/filter/transform.rs`と`src/selection.rs`の実関数を呼んで検証する。

## 再実行

画像変換の期待値を見直すときは、画素のずれと丸め誤差を区別するため、`.claude/skills/image-transform-boundaries/references/coverage.md`を読む。
Windowsで次を実行する。
Linuxではコンパイルまで行い、合否はWindows CIで判定する。

```powershell
mise exec -- cargo test --locked filter::transform::exhaustive::
```

## 追従

反例を見逃さないよう、製品の変更が座標の契約・演算型・有効入力の範囲を変えたかを調べる。
反例が出たらテストの期待式の誤りと実関数の欠陥を分ける。
期待式が誤っていれば契約に合わせ、実関数の欠陥なら期待値を弱めず実装を直す。
試験が欠陥を検出することは、任意角回転の判定を最終行と列を除く条件に一時変更し、失敗と復元後の結果を比べて確かめる。

未検証の変更を検証済みと記録しないよう、試験を実行して結果を確認するまでは追従記録を保つ。
確認後に次のコマンドで更新する。

```shell
uvx --exclude-newer-package pyfltr2=false --from pyfltr2 pyfltr verification-sync --update .claude/skills/image-transform-boundaries/SKILL.md
```
