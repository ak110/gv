# AGENTS.md: gv

gvは多形式対応と高速な画像切り替えを重視する、Rust製の単一ユーザー向けWindows画像ビューアーである。
開発担当は画像の表示・保存や自己更新を壊さず、検証中もユーザーの作業を妨げないようにする。

## 作業に応じた規範

ユーザーが決めた目的・要件・選好と操作の認可を守り、その範囲で技術的な手段は担当が選ぶ。
実装から読み取りにくい設計判断と不変条件は[アーキテクチャ](docs/development/architecture.md)で確かめる。

次の表から、作業に当たる基準を先に開く。

| 作業                                         | 開く基準                                                                                                                    |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| コード・スクリプト・CI設定を書く・直す       | `agent-basics:coding-standards`「実装の共通基準」（Rustなど言語別の資料は、同スキル「適用する基準の選び方」の表に当たる時） |
| テストを書く・直す、検証方法を選ぶ           | `agent-basics:testing-standards`                                                                                            |
| 画面・通知を書く・直す                       | `agent-basics:ui-ux-standards`                                                                                              |
| 設計を決める・変える                         | `agent-basics:design-standards`                                                                                             |
| 文書・コメント・画面やログの文言を書く・直す | `agent-basics:writing-standards`                                                                                            |
| レビューする                                 | `agent-basics:review-standards`                                                                                             |
| 受けた指摘の採否と直し方を決める             | `agent-basics:reviewee-standards`                                                                                           |

agent-basicsの導入は[初回セットアップ](docs/development/development.md#初回セットアップ)を参照する。

次の固有規約も適用する。

- `src/**/*.rs`の編集時は自動ロードされる[コーディング規約](.claude/rules/coding-standards.md)でロックpoison、TOMLの定義元、自然順比較、エラー処理を確かめる
- `unsafe`ブロックを追加・変更した直後は必ず対象ファイルの絶対パスをサブエージェント`unsafe-reviewer`に渡してレビューを依頼する
  - `unsafe`を含むファイルでもブロックの追加・変更がなければ通常どおりレビューする
  - SAFETYコメントの粒度は[unsafe-reviewerの定義](.claude/agents/unsafe-reviewer.md)に従う
- 画像の範囲抽出・反転・回転・拡縮の対象コードを変更したら、画素と寸法の境界を検証するため`image-transform-boundaries`を起動する
- 公開済みの配布版か取り込み前のビルドを実際に操作して確かめる時は、ユーザーへ操作を頼む前に`verify`を起動する
- 自己更新の処理を変更したら、更新中断時の復旧を検証するため`update-recovery`を起動する

プロジェクトスキルの本文は`.claude/skills/<スキル名>/SKILL.md`にある。

## 開発と検証

環境間で検証条件をそろえるため、Rust・Node.js・pnpmなどはmise経由で実行し、`mise.toml`のタスクを使う。

- Linux（Debian/Ubuntu）では最初に`mise run setup-linux`を実行する
  - Git管理外の`.mise.local.toml`にcargo-xwinの設定が入り、`mise run build`と`mise run test`でWindows向けにコンパイルできる
  - 成果物は`target/x86_64-pc-windows-msvc/`に出力される
  - `--cfg gv_no_rar`でRAR展開がビルド・clippy・テストのコンパイルから外れるため、RARを含むテストの合否はWindows CIで判定する
- 整形と軽量lintには`mise run format`、コミット前の全チェックには`mise run test`を使う
  - 特定ファイルの検証には`uvx --exclude-newer-package pyfltr2=false --from pyfltr2 pyfltr run <path>`を使う
  - 修正後の再実行は`--commands=cargo-clippy,cargo-test`などで対象を絞り、最終検証はCIに委ねる
- pre-commitには`mise exec -- prek`を使う
  - `core.hooksPath`が設定済みならセットアップは既存のフックとGit設定を保持するため、コミット前に[初回セットアップ](docs/development/development.md#初回セットアップ)に従ってprekも手動で実行する

## Windowsテストの実行場所

通常のテスト（`cargo test`・`mise run test`）は起動時に専用の非対話ウィンドウステーションとデスクトップへ移る（`src/test_desktop_isolation.rs`）。そのためログオン中のWindowsでもユーザーの画面にウィンドウを出さず、クリップボードの中身も変更しない。
実画面とGPUで計測する`mise run bench`と`mise run bench-memory`だけは明示的に実行するときに対話デスクトップを使う。
Linuxの`mise run test`はテストのコンパイルまでなので、Windowsの実行結果はWindows CIまたはWindows環境で判定する。

## リリース

未コミット変更や公開先の取り違えを防ぐため、リリースの認可があるときは[リリース手順](docs/development/development.md#リリース手順)で導入元と初回の起動方法を確かめ、`releaser patch`（minor・majorも同様）を使う。
releaserは未コミット変更と既定ブランチを確認し、プッシュとCI完了待機を経てリリースする。
