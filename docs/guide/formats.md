---
description: ぐらびゅが開ける画像、PDF、アーカイブの形式と、Susieプラグインで追加できる形式。
---

# 対応フォーマット

## 画像 (標準対応)

JPEG、PNG、GIF、BMP、WebP

## PDF

各ページを1枚の画像として表示する。

## アーカイブ

ZIP / cbz, RAR / cbr, 7z

## Susieプラグイン

64bit Susieプラグイン (.sph / .spi) に対応している。
実行ファイルと同じディレクトリの `spi/` フォルダにプラグインDLLを配置すると自動検出される。

```text
ぐらびゅ.exe
spi/
  ifXXX.sph    ← 画像プラグイン
  axXXX.spi    ← アーカイブプラグイン
```
