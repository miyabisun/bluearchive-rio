# 開発とメンテナンス

Rio のソースコードからビルド・検査を行う手順と、生徒データや Rust ツールチェインの更新方法を説明します。

## ビルドと検査

[Rust](https://www.rust-lang.org/ja/tools/install)（`rustup`）を導入した環境でビルドできます。使用するツールチェインのバージョンは `rust-toolchain.toml` で指定しており、初回実行時に自動導入される仕組みです。ウィンドウ描画には [GPUI](https://www.gpui.rs/) を使用し、UI の設計規則は [DESIGN.md](../DESIGN.md) にまとめています。

```sh
cargo build --release
```

生成された実行ファイルは `target\release\bluearchive-rio.exe` に出力されます。

コミット前の一括検査は `sh tools/checks.sh` で実行します。内部では次の 3 コマンドと、後述する Rust バージョン追従スクリプトのテストが走ります。

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

クローン後に 1 回 `git config core.hooksPath .githooks` を実行しておくと、`main` ブランチやタグへの push 前に同じ検査とツールチェイン確認が自動で動きます。

## 画面読み取りテストとフィクスチャ

`tests/` 配下の統合テスト（`history.rs`・`list.rs`・`opponent.rs`・`formation.rs`・`standby.rs`・`ranking.rs`）は、`tests/fixtures/` に置いた実ゲーム画面のスクリーンショットを読み取って検証します。

他プレイヤーの名前やプロフィール画像が写り込むため、`tests/fixtures/` の画像は公開リポジトリに含めていません。手元で画面読み取りの統合テストをすべて走らせる場合は、ローカルの `tests/fixtures/` に検証用スクリーンショットを配置します。

## 生徒データの更新と参照画像の再生成

ゲームに新しい生徒が実装されたときは、次の手順で組み込みデータを更新します。

1. `powershell -File tools/schaledb/update.ps1` を実行し、[SchaleDB](https://schaledb.com/) から日本版の生徒一覧（射程・遮蔽情報を含む）とアイコンを `data/schaledb/` に取得します。
2. 生徒名にこれまで登場しなかった新しい文字が含まれる場合は、[Noto Sans JP](https://github.com/notofonts/noto-cjk/tree/main/Sans/SubsetOTF/JP) の `NotoSansJP-Bold.otf` と `NotoSansJP-Regular.otf` を置いたフォルダを指定して `cargo run --example make_refs -- <フォントフォルダ>` を実行し、オーバーレイ用の文字画像（`data/words/`）と生徒名判定用の字形（`data/names/glyphs.*`）を再生成します（不足文字があるとテストで検出されます）。

`cargo run --example make_refs` を引数なしで実行すると、`tests/fixtures/` のスクリーンショットから各画面の題字・アイコン・数字・時刻・名札文字の手本画像（`data/`）を切り出し直します。手本画像には他プレイヤーの名前やアイコンが一切入らない領域だけを切り出します。

## Rust バージョンの追従とリリース

このリポジトリの Rust バージョンは固定し続けず、GitHub Actions の `windows-latest` ランナーが搭載する最新の安定版へ追従します。バージョン番号の記載箇所は `rust-toolchain.toml` の 1 か所だけです。

| 目的 | コマンド | 動作 |
| --- | --- | --- |
| 差分確認 | `bash tools/rust/follow.sh` | リポジトリと GitHub ランナーの Rust バージョンを比較し、遅れていれば終了コード 10 を返す |
| 自動追従 | `bash tools/rust/follow.sh --apply` | `rust-toolchain.toml` を更新し、全検査を通過したらコミットする（失敗時は変更を戻す） |
| 修正込みで追従 | `bash tools/rust/follow.sh --mend` | `rust-toolchain.toml` のみ書き換える。新しい clippy 指摘などを修正してから `--apply` で 1 コミットにまとめる |

`.githooks/pre-push` は push のたびにランナーのバージョン（[actions/runner-images](https://github.com/actions/runner-images)）を確認し、遅れている場合は追従コミットを作成して一旦 push を止めます。再度 push すれば追従コミットも一緒に送信される仕組みです。`gh` コマンドが無い環境やオフライン時、または `FOLLOW_RUST=off` を指定したときはこの確認をスキップします。

追従コミット（`chore: follow Rust …`）が push されると、GitHub Actions（`.github/workflows/release.yml`）は公開を行わずにビルドだけを実行し、新しいツールチェインのコンパイルキャッシュを温めます。本番の配布バイナリ（`bluearchive-rio-x86_64-pc-windows-msvc.exe` と `.sha256`）は、`release: vX.Y.Z` コミットと対応する `vX.Y.Z` タグが `main` に push されたときにビルド・公開されます。
