---
description: ぐらびゅの開発環境の構築、開発コマンド、サプライチェーン攻撃対策、文書サイトの運用、表示時間の測定、リリース手順。
---

# 開発ガイド

## 開発環境の構築手順

### 必要環境

- mise
- Visual Studio Build Tools（C++ ビルドツール）

### 初回セットアップ

```cmd
mise install && mise run setup
```

WindowsでもLinuxでも、Gitの`core.hooksPath`が設定済みの場合、`mise run setup`はフックとGitの設定を変更しない。
この場合はコミット前に`mise exec -- prek run --all-files`と`mise run test`を実行する。

コーディングエージェントで開発する場合は、共通品質基準のプラグイン`agent-basics`（マーケットプレイス`ak110-dotfiles`）を導入する。
Claude Codeでは、`.claude/settings.json`がマーケットプレイスの登録とプラグインの有効化をプロジェクトで共有する。
未導入の端末ではプロジェクトを開いたときに導入を案内されるため、それに従うか次のコマンドで導入する。

```cmd
claude plugin marketplace add ak110/dotfiles
claude plugin install agent-basics@ak110-dotfiles
```

Codexでは、`.codex/config.toml`がプラグインを有効にするだけで、マーケットプレイスの登録とプラグインの導入は行わない。
各端末で次のコマンドを1回実行する。

```cmd
codex plugin marketplace add ak110/dotfiles
codex plugin add agent-basics@ak110-dotfiles
```

agent-toolkitは任意であり、gvの開発に必須ではない。

### Linuxからのクロスビルド

Linux（Debian/Ubuntu）では、Windowsターゲット（x86_64-pc-windows-msvc）向けに
cargo-xwinでクロスビルドする環境を次のコマンドで構築する。

```bash
mise install && mise run setup-linux
```

`mise run setup-linux`はclang・lld・llvmが揃っていなければ`sudo apt-get`で導入し、Rustのターゲットとcargo-xwinを導入する。
続けてcargo-xwinが取得するMicrosoftのCRT・Windows SDK（利用はMicrosoftのライセンスへの同意を前提とする）の環境を
Git管理外の`.mise.local.toml`へ保存し、`mise run setup`の手順も実行する。再実行しても同じ設定になる。

構築後は`mise run test`・`mise run build`をWindowsと同じ手順で使える。Windowsとの違いは次のとおり。

- RAR展開を除外してビルドする（`--cfg gv_no_rar`）。LinuxでビルドしたexeはRARを開けない
- `cargo test`はテストのコンパイルまでとし、テストの実行はWindows CIが担う
- 成果物は`target/x86_64-pc-windows-msvc/`配下へ出力される（リリースexeは`target/x86_64-pc-windows-msvc/release/ぐらびゅ.exe`）

Linuxの`mise run test`は、新しい作業ツリーにテスト用の依存のビルド結果をコピーする。
共有キャッシュは`$XDG_CACHE_HOME/gv/test-deps`（既定は`~/.cache/gv/test-deps`）にある。
ディスクを空けるには、全作業ツリーの`mise run test`が終わってからこのディレクトリを削除する。

再利用を確かめるには、依存とツールチェーンが同じ新しい作業ツリーを2つ用意する。
どちらにも`target/x86_64-pc-windows-msvc/debug`がない状態から始める。
1つ目で`mise run test`が成功したら、2つ目で`scripts/check_test_deps_linux.sh`を1回実行する。
このスクリプトは`mise run test`中に依存のクレートをコンパイルすると失敗する。

## 開発コマンド

| コマンド                                          | 説明                                                        |
| ------------------------------------------------- | ----------------------------------------------------------- |
| `mise run setup`                                  | 開発環境のセットアップ                                      |
| `mise run setup-linux`                            | Linuxからのクロスビルド環境のセットアップ（前述）           |
| `mise run format`                                 | フォーマット + 軽量lint（開発時の手動実行用。自動修正あり） |
| `mise run test`                                   | 全チェック実行（これを通過すればコミット可能）              |
| `mise run build`                                  | リリースビルド                                              |
| `mise run clean`                                  | ビルド成果物の削除                                          |
| `mise run update`                                 | 依存パッケージの更新                                        |
| `mise run docs`                                   | ドキュメントのローカルプレビュー                            |
| `mise run bench`                                  | 表示時間の測定（後述）                                      |
| `mise run bench-memory`                           | 巨大画像の表示時間とプロセスメモリーの測定                  |
| `mise run bench-compare -- <基準JSON> <比較JSON>` | 表示時間の測定結果2件の比較                                 |

### 任意の設計点検

Linuxのクロスビルド環境を用意した後、リポジトリのルートで
[deslop-please](https://github.com/deterministic-machines/deslop-please/tree/64d43a31e194f191b7b0b80861d12c5fa1a0dbf6)を導入して実行する。
ツール本体はLinux向けにビルドし、点検対象はRARを除いたWindows向けのコードとする。

```bash
mise exec -- rustup component add rust-analyzer rust-src
mise exec -- cargo install --target x86_64-unknown-linux-gnu --locked \
  --git https://github.com/deterministic-machines/deslop-please \
  --rev 64d43a31e194f191b7b0b80861d12c5fa1a0dbf6 deslop-please
RUSTFLAGS='--cfg gv_no_rar' mise exec -- deslop-please --target x86_64-pc-windows-msvc --json
```

設計の見直しでは、`field-leak`（フィールドへの外部依存）、`module-cycle`（モジュール間の循環）、
`tangle`（親子モジュール間の責務の混在）、`shallow-module`（モジュール内部の過剰な公開）を確認する。
診断は調査の起点であり、全件を修正する必要はない。
読み取り専用の参照や、同じ型の実装を分割したモジュール間の依存は修正対象から外す。
別のモジュールが所有する状態を利用側で書き換え、再適用や通知まで利用側が担っている場合は、
状態の変更と後処理を所有側の1つの操作にまとめる。
診断がある場合は終了コード1となる。この点検はCIや`mise run test`の合否条件には含めない。

## サプライチェーン攻撃対策

ロックファイルの尊重、公開待機、ピン留め、脆弱性監査の4点を基本方針とする。
Rustは`Cargo.lock`、ドキュメント用のpnpm依存は`pnpm-lock.yaml`、miseが導入する開発ツールは`mise.lock`をバージョン管理する。
依存の更新は`mise run update`で行い、`mise.lock`も同じタスクの`mise lock --bump`で更新する。
公開待機は公開から一定期間たったバージョンだけを取り込む待機であり、`pnpm-workspace.yaml`の`minimumReleaseAge`、`pyproject.toml`の`exclude-newer`、`.github/dependabot.yaml`の`cooldown`で設定する。

`cargo-deny`（`deny.toml`設定）でライセンスチェックと脆弱性アドバイザリチェックを実施する。
`mise run test`に組み込まれているため、コミット前に自動実行される。
`master` 宛てのPRでは、追加・更新される依存の既知の脆弱性をGitHub ActionsのDependency Reviewで確認する。
このチェックはマージ条件には加えない。導入後に公表される脆弱性は既存の定期監査で確認する。

`Dependency Audit`ワークフローは、毎週月曜日の02:23 UTC（日本時間では同日11:23）にWindowsで実行する。
手動実行にも対応し、依存を更新しない期間（ロックファイルが変わらない期間）に公開された脆弱性を検出する。
Rustは`cargo-deny --locked check advisories`、pnpmは開発依存を含む`pnpm audit`で監査する。
Rustの監査が失敗してもpnpmの監査を続け、各監査の検出とツールの失敗をActionsの結果に残す。

ロックファイルを持つデスクトップアプリとしてGitHubのsecurity alertsは有効に保つ。
Dependabotのsecurity updatesによる自動修正PRは無効にし、version updatesの設定は維持する。
監査の検出を確認してから手動で依存を更新し、Windowsのテストを通して公開する。
監査の失敗は脆弱性の検出か、通信・セットアップなどの失敗かをログで確認する。
結果は[ActionsのDependency Audit](https://github.com/ak110/gv/actions/workflows/audit.yaml)と
リポジトリのSecurityにあるDependabot alertsで確認する。

GitHub Actionsのワークフローは`pinact`でハッシュピン留めして実行する
（`mise run update`でハッシュピン更新が可能）。

## ドキュメントサイト運用

ドキュメントはGitHub Pagesでホストする（URL: <https://ak110.github.io/gv/>）。

- ローカルプレビュー: `mise run docs`
- ページを足す時は、frontmatterの`description`にそのページの内容を表す文を書く。`description`が無いページと、他のページと同じ`description`のページがあると、`pnpm run docs:build`が失敗する
- 自動デプロイ: masterブランチへのプッシュ時に`Docs`ワークフローが自動実行される（`docs/`以下または`package.json`の変更時のみ）
  - ビルドしたサイトのリンク（トップページのfrontmatterとナビゲーションのリンク、見出しへのリンク、外部URLを含む）の到達先をlycheeで確かめ、全て到達できた場合だけ公開する
  - 外部URLの一時的な障害（429・5xx・タイムアウト）は到達できない扱いにしない

利用者向けガイド（`docs/guide/`）とREADMEの使い方の説明には、画面・メニュー・ダイアログ・`F1`のヘルプ・配布TOMLのコメントを見ても分からず、知らないと目的を果たせないか損をすることだけを書く。

## 表示時間の測定

`mise run bench`は変更前後の画像の表示時間を同じ条件で比べるための測定である。
Windows実機でリリースプロファイルのテスト（`app::benchmark::tests::display_benchmark`）を実行する。
GPUとウィンドウを使って測るため`#[ignore]`とし、通常の`cargo test`とCIでは実行しない。
入力は測定ごとに一時フォルダへ再生成するため、利用者の画像フォルダへは書き込まない。

値は表示を要求する直前から、対象画像の描画が成功した（`EndDraw`が成功した）時点までの経過時間であり、デコードだけの時間ではない。
表示時間とメモリーの結果はリポジトリ直下の `bench-results/` にJSONで保存する。`mise run clean` では削除されない。
表示時間の結果は `mise run bench-compare -- <基準JSON> <比較JSON>` で比較する。
`mise run clean` を実行する前に古い結果を `target/gv-bench/` から `bench-results/` へ移す。
OSのファイルキャッシュは排除していないため、異なる環境で比較する場合はJSONの環境・条件も確認する。

`mise run bench-memory`は巨大画像の連続表示と、UIが先読み応答を回収しない状態のプロセス全体のメモリーをWindows実機で測る。
キャッシュ予算はアプリ全体の使用量の上限ではない。
デコード中のバッファ、表示中の画像、未回収の応答、描画資源は別にメモリーを使うため、全体の使用量を評価するときはこの測定を使う。
素材生成側のピークを分離できることを確かめる負荷は、`GV_BENCH_MATERIAL_PADDING_MIB`環境変数へMiB単位で指定できる（既定0）。

## リリース手順

`releaser`でリリースする。これは作者の[dotfiles](https://github.com/ak110/dotfiles)が提供するコマンドであり、
gvの`mise install`と`mise run setup`には含まれない。
GitとGitHub CLI（`gh`）をPATHへ追加し、`gh auth login`で公開先リポジトリへ書き込めるアカウントに認証する。
GitHub CLIは[公式の導入案内](https://cli.github.com/)から導入する。

`releaser`を導入していない環境では、gvと同じ親フォルダへdotfilesを取得する。
以下はgvのルートで実行するWindowsのコマンド例である。
`uv run --project`はdotfilesの依存とコマンドを解決し、リリース対象の作業フォルダはgvのまま保つ。

```cmd
git clone https://github.com/ak110/dotfiles.git ..\dotfiles
uv run --project "..\dotfiles" --frozen --no-dev releaser --help
```

dotfilesが既に別の場所にある場合は`..\dotfiles`をそのパスに置き換え、引用符で囲む。

Pythonの必要バージョンと依存はdotfilesの`pyproject.toml`と`uv.lock`に従う。
`--frozen`を付け、導入のためにロックファイルを更新しない。

既定ブランチで、未コミット変更がないことを確認してから、更新種別を1つ選ぶ。
未プッシュのコミットがあれば`releaser`がプッシュし、CI完了を待ってからリリースする。
majorはユーザーが明示的に指定した場合だけ実行する。

```cmd
uv run --project "..\dotfiles" --frozen --no-dev releaser patch
uv run --project "..\dotfiles" --frozen --no-dev releaser minor
uv run --project "..\dotfiles" --frozen --no-dev releaser major
```

dotfilesのコマンドが既にPATH上にあれば、同じ処理を`releaser patch`などで実行できる。
`releaser`はCI完了を待ち、リリースワークフローを起動・監視してローカルを同期する。
`scripts/release.py`はワークフロー内部の補助処理であり、開発者は`releaser`から起動する。

### 既存タグのZIPを補完する

タグの作成後にReleaseへZIPを載せる処理が失敗した場合は、同じバージョンのZIPを補完する。
再実行では元のrefとコミットを使う。
元のReleaseワークフローを再実行する前に、その実行のワークフローが必須入力`expected_sha`と起動時のコミットSHAの一致を確認することを確かめる。
さらに、実行ログで補完対象と同じタグが選ばれていることを確認する。
タグから起動した実行なら、そのタグが指すコミットと元の実行のコミットが一致することを確かめる。
`master`から新規リリースを起動した実行なら、タグが指すコミットの親が元の実行のコミットと一致することを確かめる。
コミットが一致しない場合や、元の実行と同じ起動コミットでCIが成功したことを確認できない場合は再実行しない。

タグを指定してReleaseワークフローを起動する場合は、次の順に確認する。
例の`v1.2.3`を元のリリース対象と同じ正規のバージョンタグに置き換える。

1. タグが指すコミットの完全なSHAを取得する。
   タグを指定すると、そのタグに含まれるワークフローが使われる。

   ```cmd
   git rev-parse --verify "refs/tags/v1.2.3^{commit}"
   git show refs/tags/v1.2.3:.github/workflows/release.yaml
   ```

   タグ側のワークフローで`expected_sha`が必須入力であり、起動時のコミットSHAと異なる場合に処理が止まることを確認する。

2. [Actions](https://github.com/ak110/gv/actions)で同じタグの`ci.yaml`が成功し、その実行のコミットSHAが手順1のSHAと一致することを確認する。
   自動リリースが作成したタグのコミットではプッシュによるCIが起動しないため、そのタグのCIの実行がなければ手動で起動する。

   ```cmd
   gh workflow run ci.yaml --ref v1.2.3
   ```

   CIが失敗した場合はログを確認し、一時的な原因なら同じタグのCIを再実行する。
   CIの成功を確認できない場合や、CIのコミットSHAがタグのコミットSHAと異なる場合は、Releaseを起動しない。

3. 同じタグを`--ref`に、CIで確認した40桁のコミットSHAを`expected_sha`に指定する。
   次の例では`CI_COMMIT_SHA`をそのSHAに置き換える。

   ```cmd
   gh workflow run release.yaml --ref v1.2.3 -f bump=PATCH -f expected_sha=CI_COMMIT_SHA
   ```

   `bump`は必須入力だが、既存タグから起動する場合はバージョン番号を変更しない。
   結果は[Actions](https://github.com/ak110/gv/actions)で確認する。

コミットSHAの一致を確認しない旧タグや元の実行は補完に使わない。
同じリリース対象を確認でき、コミットSHAが異なる場合に処理を止める既存の手順が見つかるまで補完を保留する。
タグが指すコミット自体の修正が必要なら、修正後のコミットでCIを成功させ、`releaser`で新しいバージョンをリリースする。
